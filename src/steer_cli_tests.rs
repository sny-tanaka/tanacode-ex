//! 作業の途中の依頼を CLI（Claude Code・Codex）に渡すときのテスト。CLI のふりは、本物を偽の API につないで測った順で
//! 答えます（測った順は `docs/architecture.md` の「作業の切れ目で届ける依頼」）。モデルには何も送りません。

use super::tests::{
    Cancel, LATE, Outcome, Run, drive_env, drive_env_run, fake_cli, final_history, posts_read,
};
use super::*;
use std::path::PathBuf;

/// 依頼が来たら tanacode-ex のツールを 1 つ呼び、その結果が返る前に標準入力へ書かれた途中の依頼を読む。結果を受けた
/// あとの振る舞いは `mode` のファイルで変える。
const CLAUDE: &str = r##"#!/bin/bash
dir=$(dirname "$0")
mode=$(cat "$dir/mode")
echo run >> "$dir/runs.txt"
prev=""
for arg in "$@"; do
  [ "$prev" = "--mcp-config" ] && config="$arg"
  prev="$arg"
done
url=$(sed -n 's/.*"url": "\([^"]*\)".*/\1/p' "$config")
auth=$(sed -n 's/.*"Authorization": "\([^"]*\)".*/\1/p' "$config")
emit() { printf '%s\n' "$1"; }
uuid() { printf '%s' "$1" | sed -n 's/.*"uuid":"\([^"]*\)".*/\1/p'; }
init() {
  cap='"interrupt_cancel_queued_v1"'
  [ "$mode" = old ] && cap='"interrupt_receipt_v1"'
  emit "{\"type\":\"system\",\"subtype\":\"init\",\"session_id\":\"sess-1\",\"capabilities\":[$cap],\"mcp_servers\":[{\"name\":\"tanacode\",\"status\":\"connected\"}]}"
}
life() { emit "{\"type\":\"command_lifecycle\",\"command_uuid\":\"$1\",\"state\":\"$2\",\"session_id\":\"sess-1\"}"; }
echo_of() { emit "{\"type\":\"user\",\"isReplay\":true,\"uuid\":\"$1\",\"parent_tool_use_id\":null,\"message\":{\"role\":\"user\",\"content\":\"x\"}}"; }
say() { emit "{\"type\":\"assistant\",\"parent_tool_use_id\":null,\"message\":{\"id\":\"$1\",\"content\":[{\"type\":\"text\",\"text\":\"$2\"}]}}"; }
result() { emit "{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"result\":\"$1\",\"session_id\":\"sess-1\"}"; }
failed() {
  emit '{"type":"result","subtype":"success","terminal_reason":"api_error","is_error":true,"result":"API Error: 400 bad","session_id":"sess-1"}'
  life "$one" cancelled
}
stopped() { emit '{"type":"result","subtype":"error_during_execution","is_error":true,"session_id":"sess-1"}'; }
answer() { emit "{\"type\":\"control_response\",\"response\":{\"subtype\":\"$2\",\"request_id\":\"$1\",\"response\":$3}}"; }
# 次の取り下げか止める要求を読んで、記録する。
asked() {
  while IFS= read -r stop; do
    case "$stop" in *'"tanacode-withdraw"'* | *'"tanacode-interrupt"'*) break ;; esac
  done
  printf '%s\n' "$stop" >> "$dir/stop.txt"
}
call() {
  curl -s -X POST "$url" -H "Authorization: $auth" -H 'content-type: application/json' \
    -H 'accept: application/json, text/event-stream' \
    -d '{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"list_workspace_files","arguments":{}}}' > /dev/null
  touch "$dir/returned"
}
# 途中の依頼を待つ。書かれないままツールの結果が返ったら、あきらめる。
wait_line() {
  while ! IFS= read -r -t 1 late; do
    [ -f "$dir/returned" ] && return 1
  done
}
user() {
  while IFS= read -r line; do
    case "$line" in *'"type":"user"'*) return 0 ;; esac
  done
  exit 0
}
# コンテキストの超過で断った後は、作り直した会話の依頼に答える。
again() {
  while user; do
    printf '%s\n' "$line" >> "$dir/again.txt"
    emit '{"type":"system","subtype":"init","session_id":"sess-2","mcp_servers":[{"name":"tanacode","status":"connected"}]}'
    say m9 "続けました"; result "続けました"
  done
}
[ -f "$dir/overflowed" ] && again
user
one=$(uuid "$line")
life "$one" started
if [ "$mode" = phone-first ]; then
  emit '{"type":"user","isReplay":true,"uuid":"p","origin":{"kind":"human"},"parent_tool_use_id":null,"message":{"role":"user","content":"スマホの依頼"}}'
  init; call; wait_line
  result "スマホへ"
  init; echo_of "$one"; say m2 "1 つ目"; result "1 つ目"; life "$one" completed
  user
fi
init
echo_of "$one"
emit '{"type":"assistant","parent_tool_use_id":null,"message":{"id":"m1","content":[{"type":"tool_use","id":"t1","name":"mcp__tanacode__list_workspace_files","input":{}}]}}'
call &
two=""
if wait_line; then
  [ -f "$dir/returned" ] && echo late-after-result >> "$dir/order.txt"
  printf '%s\n' "$late" >> "$dir/late.txt"
  two=$(uuid "$late")
  life "$two" queued
fi
wait
emit '{"type":"user","parent_tool_use_id":null,"message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":"a.txt","is_error":false}]}}'
case "$mode" in
  step)
    echo_of "$two"; life "$two" started
    say m2 "両方しました"; life "$two" completed; result "両方しました"; life "$one" completed
    ;;
  overflow)
    echo_of "$two"; life "$two" started; touch "$dir/overflowed"
    emit '{"type":"result","subtype":"success","terminal_reason":"prompt_too_long","is_error":true,"result":"Prompt is too long","session_id":"sess-1"}'
    again
    ;;
  after | after-stop)
    say m2 "1 つ目"; result "1 つ目"; life "$one" completed; life "$two" started; init; echo_of "$two"
    if [ "$mode" = after-stop ]; then
      touch "$dir/waiting"
      while IFS= read -r stop; do case "$stop" in *'"interrupt"'*) break ;; esac; done
      emit '{"type":"result","subtype":"error_during_execution","is_error":true,"session_id":"sess-1"}'
    else
      say m3 "2 つ目"; result "2 つ目"
    fi
    ;;
  failed)
    failed; life "$two" started; init; echo_of "$two"; say m3 "2 つ目"; result "2 つ目"; life "$two" completed
    ;;
  failed-hook)
    failed; life "$two" started; life "$two" completed
    ;;
  phone)
    say m2 "1 つ目"; result "1 つ目"; life "$one" completed
    emit '{"type":"user","isReplay":true,"uuid":"p","origin":{"kind":"human"},"parent_tool_use_id":null,"message":{"role":"user","content":"スマホの依頼"}}'
    say p1 "スマホへ"; result "スマホへ"
    init; echo_of "$two"; say m3 "2 つ目"; result "2 つ目"
    ;;
  stop)
    touch "$dir/waiting"
    asked; life "$two" cancelled; answer tanacode-withdraw success '{"cancelled":true}'
    asked; answer tanacode-interrupt success '{"still_queued":["phone"]}'
    stopped; life "$one" cancelled
    ;;
  stop-late)
    # 取り下げが間に合わず、止めたターンのあとに途中の依頼のターンが始まる。
    touch "$dir/waiting"
    asked; answer tanacode-withdraw success '{"cancelled":false}'
    asked; answer tanacode-interrupt success '{"still_queued":[]}'
    stopped; life "$one" cancelled; life "$two" started; init; echo_of "$two"
    asked; stopped; life "$two" cancelled
    ;;
  stop-all)
    # 1 件だけの取り下げを知らない。
    touch "$dir/waiting"
    asked; answer tanacode-withdraw error '{}'
    asked; answer tanacode-interrupt success "{\"still_queued\":[\"$two\"]}"
    asked; life "$two" cancelled
    answer tanacode-interrupt success "{\"still_queued\":[],\"cancelled\":[\"$two\"]}"
    stopped; life "$one" cancelled
    ;;
  hook)
    life "$two" started; life "$two" completed; say m2 "1 つ目"; result "1 つ目"; life "$one" completed
    ;;
  silent | old) say m2 "1 つ目"; result "1 つ目"; life "$one" completed ;;
  crash) exit 3 ;;
esac
user
"##;

/// 会話の始まりと依頼に答え、tanacode-ex のツールを 1 つ呼ぶ app-server のふり。
const CODEX: &str = r##"#!/bin/bash
dir=$(dirname "$0")
mode=$(cat "$dir/mode")
emit() { printf '%s\n' "$1"; }
field() { printf '%s' "$1" | sed -n "s/.*\"$2\":\"\([^\"]*\)\".*/\1/p"; }
number() { printf '%s' "$1" | sed -n 's/^{"id":\([0-9]*\),.*/\1/p'; }
said() {
  client=",\"clientId\":\"$1\""
  [ "$mode" = old ] && client=""
  emit "{\"method\":\"item/started\",\"params\":{\"item\":{\"type\":\"userMessage\",\"id\":\"u\"$client}}}"
  emit "{\"method\":\"item/completed\",\"params\":{\"item\":{\"type\":\"userMessage\",\"id\":\"u\"$client}}}"
}
ended() { emit "{\"method\":\"turn/completed\",\"params\":{\"turn\":{\"id\":\"turn-1\",\"status\":\"$1\"}}}"; }
call() {
  curl -s -X POST "$url" -H "Authorization: Bearer $TANACODE_EX_MCP_TOKEN" -H 'content-type: application/json' \
    -H 'accept: application/json, text/event-stream' \
    -d '{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"write_workspace_file","arguments":{"path":"a.txt","content":"1"}}}' > /dev/null
  touch "$dir/returned"
}
# 途中の依頼を待つ。書かれないままツールの結果が返ったら、あきらめる。
wait_line() {
  while ! IFS= read -r -t 1 late; do
    [ -f "$dir/returned" ] && return 1
  done
}
[ "$1" = "app-server" ] || exit 2
while IFS= read -r line; do
  id=$(number "$line")
  case "$(field "$line" method)" in
    initialize) emit "{\"id\":$id,\"result\":{}}" ;;
    thread/start)
      url=$(field "$line" mcp_servers.tanacode.url)
      policy=$(field "$line" approvalPolicy)
      emit "{\"id\":$id,\"result\":{\"approvalPolicy\":\"$policy\",\"thread\":{\"id\":\"thr-1\"}}}"
      ;;
    turn/start)
      emit "{\"id\":$id,\"result\":{\"turn\":{\"id\":\"turn-1\",\"status\":\"inProgress\"}}}"
      said "$(field "$line" clientUserMessageId)"
      if [ -f "$dir/overflowed" ]; then
        printf '%s\n' "$line" >> "$dir/again.txt"
        emit '{"method":"item/completed","params":{"item":{"type":"agentMessage","id":"m9","text":"続けました"}}}'
        ended completed
        continue
      fi
      if [ "$mode" = builtin-crash ]; then
        # 組み込みのコマンドを動かしている間に落ちる。
        cmd='"type":"commandExecution","id":"c1","command":"/bin/sh -lc '"'"'ls'"'"'"'
        emit "{\"method\":\"item/started\",\"params\":{\"item\":{$cmd,\"status\":\"inProgress\"}}}"
        emit "{\"id\":900,\"method\":\"item/commandExecution/requestApproval\",\"params\":{\"kind\":\"command\",\"itemId\":\"c1\",\"command\":\"ls\"}}"
        IFS= read -r allowed
        printf '%s\n' "$allowed" > "$dir/allowed.txt"
        exit 3
      fi
      call &
      if wait_line; then
        # 画像を添えた依頼の前に、モデルが画像を読めるかを聞かれる。
        if [ "$(field "$late" method)" = model/list ]; then
          printf '%s\n' "$late" >> "$dir/models.txt"
          kinds='"text","image"'
          [ "$mode" = blind ] && kinds='"text"'
          case "$mode" in
            list-silent) ;;
            list-error) emit "{\"id\":$(number "$late"),\"error\":{\"code\":-32600,\"message\":\"no\"}}" ;;
            *) emit "{\"id\":$(number "$late"),\"result\":{\"data\":[{\"model\":\"other\",\"inputModalities\":[\"text\"]},{\"model\":\"example-model\",\"inputModalities\":[$kinds]}]}}" ;;
          esac
          late=""
          wait_line
        fi
        [ -n "$late" ] && cp "$(field "$late" path)" "$dir/got.png" 2> /dev/null
        [ -f "$dir/returned" ] && echo late-after-result >> "$dir/order.txt"
        [ -n "$late" ] && printf '%s\n' "$late" >> "$dir/late.txt"
        two=$(field "$late" clientUserMessageId)
        rpc=$(number "$late")
        if [ "$mode" = refused ]; then
          emit "{\"id\":$rpc,\"error\":{\"code\":-32600,\"message\":\"no active turn to steer\"}}"
        elif [ "$mode" != crossed ]; then
          emit "{\"id\":$rpc,\"result\":{\"turnId\":\"turn-1\"}}"
        fi
      fi
      case "$mode" in
        crossed)
          ended completed
          emit "{\"id\":$rpc,\"error\":{\"code\":-32600,\"message\":\"no active turn to steer\"}}"
          ;;
        stop)
          wait; touch "$dir/waiting"
          IFS= read -r stop
          emit "{\"id\":$(number "$stop"),\"result\":{}}"
          ended interrupted
          ;;
        crash) wait; exit 3 ;;
        overflow)
          wait; said "$two"; touch "$dir/overflowed"
          emit '{"method":"turn/completed","params":{"turn":{"id":"turn-1","status":"failed","error":{"message":"full","codexErrorInfo":"contextWindowExceeded"}}}}'
          ;;
        list-silent)
          # 答えないまま次のツールを使う。また聞かれないかを見る。
          wait
          call &
          IFS= read -r -t 2 again && printf '%s\n' "$again" >> "$dir/models.txt"
          wait
          emit '{"method":"item/completed","params":{"item":{"type":"agentMessage","id":"m1","text":"しました"}}}'
          ended completed
          ;;
        *)
          wait
          [ "$mode" = step ] && said "$two"
          emit '{"method":"item/completed","params":{"item":{"type":"agentMessage","id":"m1","text":"しました"}}}'
          ended completed
          ;;
      esac
      ;;
  esac
done
"##;

struct Steered {
    outcome: Outcome,
    /// 終わったときの判定に見せる、途中の追加の数。
    added: usize,
    /// 届いたか分からず、取り消しとしてだけ見せる物の数。
    unsure: usize,
    /// 始める前に断り続けた操作を、まだ止めているか。
    stops: bool,
    slot: provider::LiveSlot,
    cli: tempfile::TempDir,
}

impl Steered {
    fn recorded(&self, name: &str) -> String {
        std::fs::read_to_string(self.cli.path().join(name)).unwrap_or_default()
    }

    /// 途中の依頼の行方の知らせ。
    fn fates(&self) -> Vec<&'static str> {
        let events = self.outcome.events.iter();
        events
            .filter_map(|event| match event {
                UiEvent::Steer(News::Arrived) => Some("arrived"),
                UiEvent::Steer(News::Returned { refused: false }) => Some("returned"),
                UiEvent::Steer(News::Returned { refused: true }) => Some("refused"),
                UiEvent::Steer(News::Later) => Some("later"),
                UiEvent::Steer(News::Unknown) => Some("unknown"),
                _ => None,
            })
            .collect()
    }

    /// 会話の文（人の依頼は `>` を付ける）。
    fn talk(&self) -> Vec<String> {
        final_history(&self.outcome)
            .iter()
            .filter_map(|message| match message {
                Message::User(text) => Some(format!("> {text}")),
                Message::Assistant { content, .. } if !content.is_empty() => Some(content.clone()),
                _ => None,
            })
            .collect()
    }

    fn read(&self) -> bool {
        self.outcome.events.iter().any(|event| {
            matches!(event, UiEvent::PostsRead(read) if read.posts == ["p-late".to_owned()])
        })
    }
}

/// `kind` の CLI のふりを `mode` で動かし、ツールの切れ目で途中の依頼を 1 件渡す。`stop` なら、CLI が待ち始めたら止める。
async fn steer(kind: ProviderKind, mode: &str, stop: bool) -> Steered {
    steer_with(kind, mode, stop, Vec::new()).await
}

fn image(size: usize) -> crate::attachment::Image {
    let mut data = b"\x89PNG\r\n\x1a\n".to_vec();
    data.resize(size, 1);
    crate::attachment::Image {
        name: "shot.png".to_owned(),
        media_type: "image/png",
        data,
    }
}

/// `steer` の、途中の依頼に画像を添える形。
async fn steer_with(
    kind: ProviderKind,
    mode: &str,
    stop: bool,
    images: Vec<crate::attachment::Image>,
) -> Steered {
    use std::os::unix::fs::PermissionsExt;
    let cli = tempfile::tempdir().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut connection = fake_cli(cli.path(), "");
    let script = if kind == ProviderKind::Claude {
        CLAUDE
    } else {
        CODEX
    };
    let path = cli.path().join("cli");
    std::fs::write(&path, script).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(cli.path().join("mode"), mode).unwrap();
    // 断られたことを接続ごとに覚えるので、テストごとに分ける。
    connection.id = format!("{}-{mode}", kind.id());
    connection.kind = kind;
    connection.cli = Some(path);

    let (tx, seen) = crate::wake::channel();
    let (forward, rx) = crate::wake::channel();
    let mut env = drive_env(dir.path(), tx);
    let slot = provider::LiveSlot::default();
    env.live = Some(slot.clone());
    env.handover = Handover::new(env.tx.clone(), Carried::load(Vec::new(), None), None);
    env.steer_waiting.set(true);
    if mode == "overflow" {
        env.memo = Some((crate::memo::MemoStore::memory(), "me".to_owned()));
        env.compact = Some(crate::compact::Compaction::new(crate::compact::Config {
            window: 200_000,
            auto_percent: 80,
        }));
    }
    let blocked = PermissionDetail::Command {
        command: "blocked".to_owned(),
        timeout_secs: 60,
        background: false,
    };
    for _ in 0..3 {
        env.refusals().refused(&blocked);
    }
    let refusals = env.work_words.refusals.clone();
    let (waiting, added) = (env.steer_waiting.clone(), env.added.clone());
    // 答えの無い `model/list` のあとの切れ目でも、もう 1 件渡す。
    let mut offers = if mode == "list-silent" { 2 } else { 1 };
    // 立ち上げたままの CLI が送り口を持ち続けるので、終わりは待たない。
    std::thread::spawn(move || {
        while let Ok(event) = seen.recv() {
            let UiEvent::Steer(News::Next(answer)) = event else {
                let _ = forward.send(event);
                continue;
            };
            offers -= 1;
            waiting.set(offers > 0);
            let request = Undelivered {
                prompt: provider::steer_prompt(kind, LATE),
                posts: Some(posts_read(&["p-late"])),
                ..Undelivered::default()
            };
            let own = crate::judge::UserText::own(LATE);
            let _ = answer.send(crate::steer::Order {
                request,
                images: images.clone(),
                files: Vec::new(),
                added: crate::judge::Added::of(&own),
                text: LATE.to_owned(),
            });
        }
    });
    let run = Run {
        connection,
        model: "example-model",
        prompt: "一覧を見て",
        history: if mode == "overflow" {
            vec![Message::User("大事な前の依頼".repeat(100))]
        } else {
            Vec::new()
        },
        provider_session: None,
        remote: false,
        images: Vec::new(),
    };
    let mark: PathBuf = cli.path().join("waiting");
    let cancel = if stop {
        Cancel::WhenExists(mark)
    } else {
        Cancel::Never
    };
    let outcome = drive_env_run(env, rx, run, |_| PermissionAnswer::Allow, cancel).await;
    let (unsure, added): (Vec<_>, Vec<_>) = added
        .with(&crate::judge::UserWords::default())
        .added
        .into_iter()
        .partition(|added| added.unsure);
    Steered {
        outcome,
        added: added.len(),
        unsure: unsure.len(),
        stops: refusals.lock().unwrap().stops(&blocked),
        slot,
        cli,
    }
}

fn close(steered: &Steered) {
    provider::close_live(&steered.slot, provider::CloseCause::AppExit);
}

fn finished(steered: &Steered) -> bool {
    matches!(steered.outcome.events.last(), Some(UiEvent::Finished))
}

fn late() -> String {
    format!("> {LATE}")
}

#[tokio::test(flavor = "multi_thread")]
async fn claude_code_にはツールの結果より先に書き_写しが出たら会話のその位置に1回だけ入れる() {
    let run = steer(ProviderKind::Claude, "step", false).await;
    assert!(finished(&run));
    assert_eq!(run.fates(), ["arrived"]);
    assert_eq!(run.talk(), ["> 一覧を見て", &late(), "両方しました"]);
    assert!(run.read() && run.added == 1);
    // ツールの結果を返す前に書いた。案内は Claude Code が添えるので付けず、スマホの発言と見分けるため origin も付けない。
    assert_eq!(run.recorded("order.txt"), "");
    let line: serde_json::Value = serde_json::from_str(run.recorded("late.txt").trim()).unwrap();
    assert_eq!(line["priority"], "next");
    assert_eq!(line["message"]["content"][0]["text"], LATE);
    assert!(line.get("origin").is_none());
    assert!(run.slot.is_open());
    close(&run);
}

/// 途中の依頼が CLI の会話に入った後、モデルが読む前に超過で会話を作り直したら、文を 1 回だけ添え直す。
#[tokio::test(flavor = "multi_thread")]
async fn 途中の依頼が入った後に会話を作り直したら_cli_にも文を添え直す() {
    for kind in [ProviderKind::Claude, ProviderKind::Codex] {
        let run = steer(kind, "overflow", false).await;
        if let Some(UiEvent::Failed(error)) = run.outcome.events.last() {
            panic!("{kind:?}: {error}");
        }
        assert_eq!(run.fates(), ["arrived"], "{kind:?}");
        let sent = run.recorded("again.txt");
        let whole = provider::steer_prompt(kind, LATE);
        let whole = serde_json::to_string(&whole).unwrap();
        assert!(sent.contains(whole.trim_matches('"')), "{kind:?}: {sent}");
        assert_eq!(sent.matches(LATE).count(), 1, "{kind:?}: {sent}");
        close(&run);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn 画像を添えた途中の依頼は_文と画像を1つの発言で_cli_に渡す() {
    let sent = image(64);
    let run = steer_with(ProviderKind::Claude, "step", false, vec![sent.clone()]).await;
    assert_eq!(run.fates(), ["arrived"]);
    let line: serde_json::Value = serde_json::from_str(run.recorded("late.txt").trim()).unwrap();
    let content = &line["message"]["content"];
    assert_eq!(content[0]["text"], LATE);
    assert_eq!(content[1]["source"]["data"], sent.base64());
    assert_eq!(run.recorded("order.txt"), "");
    close(&run);

    let run = steer_with(ProviderKind::Codex, "step", false, vec![sent.clone()]).await;
    assert!(finished(&run));
    assert_eq!(run.fates(), ["arrived"]);
    assert_eq!(run.recorded("models.txt").lines().count(), 1);
    let line: serde_json::Value = serde_json::from_str(run.recorded("late.txt").trim()).unwrap();
    let input = line["params"]["input"].as_array().unwrap();
    assert_eq!(input.len(), 2);
    assert!(input[0]["text"].as_str().unwrap().contains(LATE));
    assert_eq!(input[1]["type"], "localImage");
    assert_eq!(
        std::fs::read(run.cli.path().join("got.png")).unwrap(),
        sent.data
    );
    assert_eq!(run.recorded("order.txt"), "");
    close(&run);
}

#[tokio::test(flavor = "multi_thread")]
async fn 画像を読めないモデルには_文も渡さず_画像つきの依頼だけを作業の後に回す() {
    let run = steer_with(ProviderKind::Codex, "blind", false, vec![image(64)]).await;
    assert!(finished(&run));
    assert_eq!(run.fates(), ["later"]);
    assert_eq!(run.recorded("late.txt"), "");
    assert_eq!((run.added, run.unsure), (0, 0));
    assert!(!run.talk().iter().any(|text| text.contains(LATE)));
    let id = format!("{}-blind", ProviderKind::Codex.id());
    assert!(!provider::steers_images(&id, "example-model"));
    assert!(provider::steers(&id, ProviderKind::Codex, "example-model"));
    close(&run);
}

#[tokio::test(flavor = "multi_thread")]
async fn 画像を読めるかの答えが無ければ_覚えずに作業の後に回し_同じ作業では聞き直さない() {
    for (mode, fates) in [
        ("list-error", &["later"][..]),
        ("list-silent", &["later", "later"][..]),
    ] {
        let run = steer_with(ProviderKind::Codex, mode, false, vec![image(64)]).await;
        assert!(finished(&run), "{mode}");
        assert_eq!(run.fates(), fates, "{mode}");
        assert_eq!(run.recorded("models.txt").lines().count(), 1, "{mode}");
        assert_eq!(run.recorded("late.txt"), "", "{mode}");
        assert_eq!((run.added, run.unsure), (0, 0), "{mode}");
        let id = format!("{}-{mode}", ProviderKind::Codex.id());
        assert!(provider::steers_images(&id, "example-model"), "{mode}");
        close(&run);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn 止めて戻した画像つきの依頼は_文も画像も会話に残さない() {
    for kind in [ProviderKind::Claude, ProviderKind::Codex] {
        let run = steer_with(kind, "stop", true, vec![image(64)]).await;
        assert_eq!(run.fates(), ["returned"], "{}", kind.id());
        assert!(!run.talk().iter().any(|text| text.contains(LATE)));
        close(&run);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn 頼みの上限に収まらない画像は_cli_に渡さず戻す() {
    // Claude の API の上限（128 MB）の半分を、base64 にしたあとの大きさで超える。
    let images = vec![image(9 * 1024 * 1024); 6];
    let run = steer_with(ProviderKind::Claude, "silent", false, images).await;
    assert!(finished(&run));
    assert_eq!(run.fates(), ["later"]);
    assert_eq!(run.recorded("late.txt"), "");
    assert_eq!((run.added, run.unsure), (0, 0));
    close(&run);
}

#[tokio::test(flavor = "multi_thread")]
async fn claude_code_が届く前にターンを終えたら_続けて始めるターンも同じ作業として読む() {
    let run = steer(ProviderKind::Claude, "after", false).await;
    assert!(finished(&run));
    assert_eq!(run.fates(), ["arrived"]);
    assert_eq!(run.talk(), ["> 一覧を見て", "1 つ目", &late(), "2 つ目"]);
    assert!(run.slot.is_open());
    close(&run);
    // 続けて始まったターンも、人が止められる。
    let run = steer(ProviderKind::Claude, "after-stop", true).await;
    assert!(matches!(
        run.outcome.events.last(),
        Some(UiEvent::Cancelled)
    ));
    assert_eq!(run.fates(), ["arrived"]);
    close(&run);
}

#[tokio::test(flavor = "multi_thread")]
async fn 途中の依頼より先にスマホのターンが始まっても_取り違えない() {
    let run = steer(ProviderKind::Claude, "phone", false).await;
    assert!(finished(&run));
    assert_eq!(run.fates(), ["arrived"]);
    let talk = [
        "> 一覧を見て",
        "1 つ目",
        "> スマホの依頼",
        "スマホへ",
        &late(),
        "2 つ目",
    ];
    assert_eq!(run.talk(), talk);
    close(&run);
}

#[tokio::test(flavor = "multi_thread")]
async fn claude_code_を止めたら_待っている依頼も取り消させて順番待ちに戻す() {
    let run = steer(ProviderKind::Claude, "stop", true).await;
    // 自分の依頼だけを取り下げ、スマホから来て待っている依頼は取り消さない。
    let asked = run.recorded("stop.txt");
    assert!(asked.contains("cancel_async_message") && !asked.contains("cancel_queued"));
    assert_eq!(asked.lines().count(), 2);
    assert_eq!(run.fates(), ["returned"]);
    assert!(!run.talk().contains(&late()));
    assert!(!run.read() && run.added + run.unsure == 0);
    assert!(run.slot.is_open());
    close(&run);
    // 1 件だけの取り下げを知らない CLI では、待っている依頼を全部取り消させる。
    let run = steer(ProviderKind::Claude, "stop-all", true).await;
    let asked = run.recorded("stop.txt");
    assert!(
        asked
            .lines()
            .last()
            .unwrap()
            .contains(r#""cancel_queued":true"#)
    );
    assert_eq!(run.fates(), ["returned"]);
    assert!(run.slot.is_open());
    close(&run);
}

#[tokio::test(flavor = "multi_thread")]
async fn 取り下げが間に合わずに始まったターンも_止める() {
    let run = steer(ProviderKind::Claude, "stop-late", true).await;
    assert!(matches!(
        run.outcome.events.last(),
        Some(UiEvent::Cancelled)
    ));
    assert_eq!(run.fates(), ["arrived"]);
    let asked = run.recorded("stop.txt");
    assert_eq!(asked.lines().count(), 3, "{asked}");
    assert!(run.slot.is_open());
    close(&run);
}

/// 会話に出た警告。
fn warnings(run: &Steered) -> Vec<&str> {
    let events = run.outcome.events.iter();
    events
        .filter_map(|event| match event {
            UiEvent::Aside(aside) if aside.kind == crate::aside::AsideKind::Warning => {
                Some(aside.name.as_str())
            }
            _ => None,
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn 元のターンが失敗しても_続けて始まる途中の依頼のターンを読み_元のエラーも見せる() {
    let run = steer(ProviderKind::Claude, "failed", false).await;
    assert!(finished(&run));
    assert_eq!(run.fates(), ["arrived"]);
    assert_eq!(run.talk(), ["> 一覧を見て", &late(), "2 つ目"]);
    assert_eq!(warnings(&run), ["API Error: 400 bad"]);
    assert_eq!((run.added, run.unsure), (1, 0));
    close(&run);
    // 続くターンが始まらなければ、元のエラーで終わる。
    let run = steer(ProviderKind::Claude, "failed-hook", false).await;
    assert_eq!(run.fates(), ["unknown"]);
    let Some(UiEvent::Failed(error)) = run.outcome.events.last() else {
        panic!("失敗で終わっていない");
    };
    assert!(error.contains("API Error: 400 bad"), "{error}");
    close(&run);
}

#[tokio::test(flavor = "multi_thread")]
async fn 断った回数は_渡せたときだけ数え直し_渡せずに戻した依頼では数え直さない() {
    for (kind, mode, stops) in [
        (ProviderKind::Claude, "phone-first", true),
        (ProviderKind::Claude, "step", false),
        (ProviderKind::Codex, "step", false),
    ] {
        let run = steer(kind, mode, false).await;
        assert_eq!(run.stops, stops, "{} {mode}", kind.id());
        close(&run);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn 渡せなかっただけの_cli_を_対応していないと覚えない() {
    // スマホのターンを先に読んでいる間にツールが終わった。
    let run = steer(ProviderKind::Claude, "phone-first", false).await;
    assert!(finished(&run));
    assert_eq!(run.fates(), ["returned"]);
    assert!(provider::steers(
        &format!("{}-phone-first", ProviderKind::Claude.id()),
        ProviderKind::Claude,
        "example-model"
    ));
    close(&run);
    // 組み込みのツールを動かしている間に CLI が落ちた。
    let run = steer(ProviderKind::Codex, "builtin-crash", false).await;
    assert!(run.recorded("allowed.txt").contains("accept"));
    assert!(!finished(&run));
    assert!(!run.fates().contains(&"refused"), "{:?}", run.fates());
    assert_eq!((run.added, run.unsure), (0, 0));
    let id = format!("{}-builtin-crash", ProviderKind::Codex.id());
    assert!(provider::steers(&id, ProviderKind::Codex, "example-model"));
    close(&run);
}

#[tokio::test(flavor = "multi_thread")]
async fn 届いたか分からない依頼は_順番待ちに戻さず分からないと知らせる() {
    // フックが拒否した・行方の知らせが来ない・CLI が落ちた。
    for (mode, open) in [("hook", true), ("silent", false), ("crash", false)] {
        let run = steer(ProviderKind::Claude, mode, false).await;
        assert_eq!(run.fates(), ["unknown"], "{mode}");
        // 許可の根拠からは外し、取り消しとしてだけ残す。
        assert_eq!((run.added, run.unsure), (0, 1), "{mode}");
        assert!(!run.talk().contains(&late()), "{mode}");
        assert_eq!(finished(&run), mode != "crash", "{mode}");
        if open {
            assert!(run.slot.is_open());
        }
        close(&run);
    }
    let run = steer(ProviderKind::Codex, "crash", false).await;
    assert_eq!(run.fates(), ["unknown"]);
    close(&run);
}

#[tokio::test(flavor = "multi_thread")]
async fn 途中の依頼に対応していない_cli_には渡さず_作業の後に回す() {
    for kind in [ProviderKind::Claude, ProviderKind::Codex] {
        let id = format!("{}-old", kind.id());
        assert!(provider::steers(&id, kind, "example-model"));
        let run = steer(kind, "old", false).await;
        assert!(finished(&run));
        assert_eq!(run.fates(), ["refused"]);
        assert_eq!(run.recorded("late.txt"), "");
        assert_eq!(run.added, 0);
        assert!(!provider::steers(&id, kind, "example-model"));
        close(&run);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn codex_には動いているターンに足し_会話に入ったと分かったら1回だけ入れる() {
    let run = steer(ProviderKind::Codex, "step", false).await;
    assert!(finished(&run));
    assert_eq!(run.fates(), ["arrived"]);
    let prompt = format!("> {}", crate::steer::message(LATE));
    assert_eq!(run.talk(), ["> 一覧を見て", &prompt, "しました"]);
    assert!(run.read() && run.added == 1);
    assert_eq!(run.recorded("order.txt"), "");
    let line: serde_json::Value = serde_json::from_str(run.recorded("late.txt").trim()).unwrap();
    assert_eq!(line["method"], "turn/steer");
    assert_eq!(line["params"]["expectedTurnId"], "turn-1");
    close(&run);
}

#[tokio::test(flavor = "multi_thread")]
async fn codex_が受け付けなかった依頼と_止めて捨てた依頼は_順番待ちに戻す() {
    // 断られた・ターンの終わりと行き違って断られた・受け付けたあとに人が止めた。
    for mode in ["refused", "crossed", "stop"] {
        let run = steer(ProviderKind::Codex, mode, mode == "stop").await;
        assert_eq!(run.fates(), ["returned"], "{mode}");
        assert_eq!(run.added, 0, "{mode}");
        assert!(!run.read(), "{mode}");
        assert!(!run.talk().iter().any(|text| text.contains(LATE)), "{mode}");
        close(&run);
    }
}
