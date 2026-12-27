//! ツールの結果に添えた、終わったコマンドの知らせを、CLI（Claude Code・Codex）がモデルに届ける前に止まったときのテスト。
//! CLI のふりは、本物を偽の API につないで確かめた順で答えます（Claude Code 2.1.358・Codex CLI 0.180.0-alpha.5.1。
//! `docs/architecture.md` の「裏のコマンドの知らせ」）。モデルには何も送りません。

use super::tests::{
    Cancel, Run, background_finishing_mid_turn, drive_env, drive_env_run, fake_cli,
};
use super::*;

/// ツールを 1 つ使い、知らせの付いた結果（か添え書き）を受けた後の振る舞いを `mode` のファイルで変える。
const CLAUDE: &str = r##"#!/bin/bash
dir=$(dirname "$0")
mode=$(cat "$dir/mode")
prev=""
for arg in "$@"; do
  [ "$prev" = "--mcp-config" ] && config="$arg"
  [ "$prev" = "--settings" ] && settings="$arg"
  prev="$arg"
done
url=$(sed -n 's/.*"url": "\([^"]*\)".*/\1/p' "$config")
auth=$(sed -n 's/.*"Authorization": "\([^"]*\)".*/\1/p' "$config")
hook=$(sed -n 's/.*"PreToolUse":\[{"hooks":\[{[^]]*"url":"\([^"]*\)".*/\1/p' "$settings")
emit() { printf '%s\n' "$1"; }
post() {
  curl -s -X POST "$1" -H "Authorization: $auth" -H 'content-type: application/json' \
    -H 'accept: application/json, text/event-stream' -d "$2"
}
tool_result() {
  emit "{\"type\":\"user\",\"parent_tool_use_id\":null,\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"tool_result\",\"tool_use_id\":\"t1\",\"content\":\"$1\",\"is_error\":$2}]}}"
}
hooked() {
  quoted=$(printf '%s' "$2" | sed 's/\\/\\\\/g; s/"/\\"/g')
  emit "{\"type\":\"system\",\"subtype\":\"hook_response\",\"hook_name\":\"PostToolUse:Bash\",\"hook_event\":\"PostToolUse\",\"output\":\"$quoted\",\"stdout\":\"$quoted\",\"stderr\":\"\",\"outcome\":\"$1\"}"
}
# 止める要求が来たら、ターンを終える。
stopped() {
  touch "$dir/waiting"
  while IFS= read -r line; do case "$line" in *'"interrupt"'*) break ;; esac; done
  [ "$1" = rejected ] && tool_result "The user doesn't want to proceed with this tool use." true
  emit '{"type":"result","subtype":"error_during_execution","is_error":true,"session_id":"sess-1"}'
}
# コンテキストの超過で断った後は、作り直した会話の依頼に答える。
again() {
  while IFS= read -r line; do case "$line" in *'"type":"user"'*) ;; *) continue ;; esac
    emit '{"type":"system","subtype":"init","session_id":"sess-2","mcp_servers":[{"name":"tanacode","status":"connected"}]}'
    emit '{"type":"assistant","parent_tool_use_id":null,"message":{"id":"m9","content":[{"type":"text","text":"続けました。"}]}}'
    emit '{"type":"result","subtype":"success","is_error":false,"result":"続けました。","session_id":"sess-2"}'
  done
  exit 0
}
[ -f "$dir/overflowed" ] && again
while IFS= read -r line; do case "$line" in *'"type":"user"'*) break ;; esac; done
emit '{"type":"system","subtype":"init","session_id":"sess-1","mcp_servers":[{"name":"tanacode","status":"connected"}]}'
case "$mode" in
  builtin-*)
    input='{"command":"touch -f ran"}'
    emit "{\"type\":\"assistant\",\"parent_tool_use_id\":null,\"message\":{\"id\":\"m1\",\"content\":[{\"type\":\"tool_use\",\"id\":\"t1\",\"name\":\"Bash\",\"input\":$input}]}}"
    common="\"tool_name\":\"Bash\",\"tool_use_id\":\"t1\",\"cwd\":\"$PWD\",\"tool_input\":$input"
    post "$hook" "{\"hook_event_name\":\"PreToolUse\",$common}" > "$dir/allowed.txt"
    given=$(post "$hook" "{\"hook_event_name\":\"PostToolUse\",$common,\"tool_response\":{\"stdout\":\"done\",\"stderr\":\"\"}}")
    text=done
    ;;
  *)
    emit '{"type":"assistant","parent_tool_use_id":null,"message":{"id":"m1","content":[{"type":"tool_use","id":"t1","name":"mcp__tanacode__run_command","input":{"command":"touch -f ran"}}]}}'
    given=$(post "$url" '{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"run_command","arguments":{"command":"touch -f ran"}}}')
    text=$(printf '%s' "$given" | sed -n 's/.*"text":"\(.*\)","type":"text".*/\1/p')
    ;;
esac
printf '%s' "$given" > "$dir/given.txt"
# 長すぎる結果は、CLI がファイルに置き、モデルには置いた場所だけを渡す。
[ "$mode" = mcp-saved ] && text="Error: result exceeds maximum allowed tokens."
case "$mode" in
  builtin-cancelled) hooked cancelled ""; stopped rejected ;;
  mcp-cancelled) stopped rejected ;;
  mcp-died) exit 3 ;;
  *)
    [ "${mode%%-*}" = builtin ] && hooked success "$given"
    tool_result "$text" false
    case "$mode" in
      *-kept) stopped ;;
      *-died | *-died-shown) exit 3 ;;
      *-overflow)
        touch "$dir/overflowed"
        emit '{"type":"result","subtype":"success","terminal_reason":"prompt_too_long","is_error":true,"result":"Prompt is too long","session_id":"sess-1"}'
        again
        ;;
      *)
        emit '{"type":"assistant","parent_tool_use_id":null,"message":{"id":"m2","content":[{"type":"text","text":"見ました。"}]}}'
        emit '{"type":"result","subtype":"success","is_error":false,"result":"見ました。","session_id":"sess-1"}'
        ;;
    esac
    ;;
esac
while IFS= read -r line; do :; done
"##;

/// `CLAUDE` と同じことをする app-server のふり。
const CODEX: &str = r##"#!/bin/bash
dir=$(dirname "$0")
mode=$(cat "$dir/mode")
emit() { printf '%s\n' "$1"; }
field() { printf '%s' "$1" | sed -n "s/.*\"$2\":\"\([^\"]*\)\".*/\1/p"; }
number() { printf '%s' "$1" | sed -n 's/^{"id":\([0-9]*\),.*/\1/p'; }
text_of() { printf '%s' "$1" | sed -n 's/.*"text":"\(.*\)","type":"text".*/\1/p'; }
item() { emit "{\"method\":\"item/$1\",\"params\":{\"item\":{$2}}}"; }
said() { item completed "\"type\":\"userMessage\",\"id\":\"u\",\"clientId\":$1,\"content\":[{\"type\":\"text\",\"text\":\"$2\"}]"; }
spoke() { item completed '"type":"agentMessage","id":"m1","text":"見ました。"'; }
overflow() {
  touch "$dir/overflowed"
  emit '{"method":"turn/completed","params":{"turn":{"id":"turn-1","status":"failed","error":{"message":"full","codexErrorInfo":"contextWindowExceeded"}}}}'
}
ended() { emit "{\"method\":\"turn/completed\",\"params\":{\"turn\":{\"id\":\"turn-1\",\"status\":\"$1\"}}}"; }
stopped() {
  touch "$dir/waiting"
  while IFS= read -r line; do case "$line" in *'"turn/interrupt"'*) break ;; esac; done
  emit "{\"id\":$(number "$line"),\"result\":{}}"
  ended interrupted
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
      said "\"$(field "$line" clientUserMessageId)\"" ""
      if [ -f "$dir/overflowed" ]; then
        spoke; ended completed
        continue
      fi
      case "$mode" in
        builtin-*)
          cmd='"type":"commandExecution","id":"c1","command":"/bin/sh -lc '"'"'touch -f ran'"'"'"'
          item started "$cmd,\"status\":\"inProgress\""
          emit "{\"id\":900,\"method\":\"item/commandExecution/requestApproval\",\"params\":{\"kind\":\"command\",\"itemId\":\"c1\",\"command\":\"touch -f ran\"}}"
          IFS= read -r allowed
          item completed "$cmd,\"status\":\"completed\",\"exitCode\":0,\"aggregatedOutput\":\"done\""
          IFS= read -r given
          printf '%s' "$given" > "$dir/given.txt"
          rpc=$(number "$given")
          [ "$mode" = builtin-crossed ] || emit "{\"id\":$rpc,\"result\":{\"turnId\":\"turn-1\"}}"
          case "$mode" in
            builtin-cancelled) stopped ;;
            builtin-died) exit 3 ;;
            builtin-crossed)
              spoke; ended completed
              emit "{\"id\":$rpc,\"error\":{\"code\":-32600,\"message\":\"no active turn to steer\"}}"
              ;;
            builtin-overflow) said null "$(text_of "$given")"; overflow ;;
            builtin-kept) said null "$(text_of "$given")"; stopped ;;
            *) said null "$(text_of "$given")"; spoke; ended completed ;;
          esac
          ;;
        *)
          call='"type":"mcpToolCall","id":"c1","server":"tanacode","tool":"run_command","arguments":{"command":"touch -f ran"}'
          item started "$call,\"status\":\"inProgress\""
          given=$(curl -s -X POST "$url" -H "Authorization: Bearer $TANACODE_EX_MCP_TOKEN" -H 'content-type: application/json' \
            -H 'accept: application/json, text/event-stream' \
            -d '{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"run_command","arguments":{"command":"touch -f ran"}}}')
          printf '%s' "$given" > "$dir/given.txt"
          [ "$mode" = mcp-died ] && exit 3
          [ "$mode" = mcp-cancelled ] && { stopped; continue; }
          item completed "$call,\"status\":\"completed\",\"result\":{\"content\":[{\"type\":\"text\",\"text\":\"$(text_of "$given")\"}]}"
          case "$mode" in
            # 出力に出た直後に止めると、Codex は結果を会話に残さないことがある。
            mcp-shown) stopped ;;
            mcp-died-shown) exit 3 ;;
            mcp-overflow) overflow ;;
            mcp-kept) item started "${call/c1/c2},\"status\":\"inProgress\""; stopped ;;
            *) spoke; ended completed ;;
          esac
          ;;
      esac
      ;;
  esac
done
"##;

/// `kind` の CLI のふりを `mode` で動かし、ツールの確認の間に裏のコマンドを 1 つ終わらせる。知らせが届いていないことに
/// 戻った数を返す（起こす予約と、次に受け取れる知らせの両方で確かめる）。
async fn left(kind: ProviderKind, mode: &str) -> usize {
    use std::os::unix::fs::PermissionsExt;
    let cli = tempfile::tempdir().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = cli.path().join("cli");
    let script = if kind == ProviderKind::Claude {
        CLAUDE
    } else {
        CODEX
    };
    std::fs::write(&path, script).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(cli.path().join("mode"), mode).unwrap();
    let connection = Connection {
        id: format!("news-{}-{mode}", kind.id()),
        kind,
        cli: Some(path),
        ..fake_cli(cli.path(), "")
    };
    let (tx, seen) = crate::wake::channel();
    let (forward, rx) = crate::wake::channel();
    let mut env = drive_env(dir.path(), tx);
    let slot = provider::LiveSlot::default();
    env.live = Some(slot.clone());
    env.handover = Handover::new(env.tx.clone(), Carried::load(Vec::new(), None), None);
    env.memo = Some((crate::memo::MemoStore::memory(), "me".to_owned()));
    env.compact = Some(crate::compact::Compaction::new(crate::compact::Config {
        window: 200_000,
        auto_percent: 50,
    }));
    let (background, scheduled, id, mut answer) = background_finishing_mid_turn(&mut env);
    // `drive_env_run` は止めるまで出来事を読まないので、ツールの確認にはここで答える。
    std::thread::spawn(move || {
        while let Ok(event) = seen.recv() {
            if let UiEvent::Permission(request) = event {
                let _ = request.answer.send(answer(&request.detail));
            } else {
                let _ = forward.send(event);
            }
        }
    });
    let run = Run {
        connection,
        model: "example-model",
        prompt: "作って",
        history: Vec::new(),
        provider_session: None,
        remote: false,
        images: Vec::new(),
    };
    let stops = ["cancelled", "kept", "shown"]
        .iter()
        .any(|end| mode.ends_with(end) && !mode.contains("died"));
    let cancel = if stops {
        Cancel::WhenExists(cli.path().join("waiting"))
    } else {
        Cancel::Never
    };
    let outcome = drive_env_run(env, rx, run, |_| PermissionAnswer::Allow, cancel).await;
    provider::close_live(&slot, provider::CloseCause::AppExit);
    let last = outcome.events.last();
    let as_planned = match last {
        Some(UiEvent::Cancelled) => stops,
        Some(UiEvent::Failed(_)) => mode.contains("died"),
        Some(UiEvent::Finished) => !stops && !mode.contains("died"),
        _ => false,
    };
    assert!(as_planned, "{kind:?} {mode}");
    let resumed = outcome.events.iter().any(|event| {
        matches!(event, UiEvent::Compact(CompactEvent::Resumed { overflow, .. }) if *overflow)
    });
    assert_eq!(resumed, mode.ends_with("overflow"), "{kind:?} {mode}");
    let given = std::fs::read_to_string(cli.path().join("given.txt")).unwrap();
    assert!(given.contains(&id), "{kind:?} {mode}: {given}");
    let waking = scheduled.list(Some("me")).len();
    assert_eq!(background.take("me").len(), waking, "{kind:?} {mode}");
    waking
}

async fn check(kind: ProviderKind, modes: &[(&str, usize)]) {
    let mut found = Vec::new();
    for (mode, _) in modes {
        found.push((*mode, left(kind, mode).await));
    }
    assert_eq!(found, modes, "{kind:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn claude_code_が知らせをモデルに届ける前に止まったら_届いていないことに戻す() {
    let modes = [
        ("builtin-cancelled", 1),
        ("builtin-died", 1),
        ("mcp-cancelled", 1),
        ("mcp-died", 1),
        ("mcp-saved", 1),
    ];
    check(ProviderKind::Claude, &modes).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn codex_が知らせをモデルに届ける前に止まったら_届いていないことに戻す() {
    let modes = [
        ("builtin-cancelled", 1),
        ("builtin-crossed", 1),
        ("builtin-died", 1),
        ("mcp-cancelled", 1),
        ("mcp-shown", 1),
        ("mcp-died", 1),
    ];
    check(ProviderKind::Codex, &modes).await;
}

/// コンテキストの超過で会話を作り直すと、CLI の会話もこちらの会話も捨てる。作り直した会話でモデルが発言しても、届いたとは
/// しない。
#[tokio::test(flavor = "multi_thread")]
async fn 超過で会話を作り直したら_知らせをもう一度だけ届ける() {
    let modes = [("builtin-overflow", 1), ("mcp-overflow", 1)];
    check(ProviderKind::Claude, &modes).await;
    check(ProviderKind::Codex, &modes).await;
}

/// 止まらなかったときと、止まっても会話に残るときは、もう一度届けない。`died-shown` は、次の依頼がこちらの会話の写しから
/// 始まり、そこに知らせが入っている。
#[tokio::test(flavor = "multi_thread")]
async fn 知らせがモデルに届いたか_続ける会話に残れば_もう一度届けない() {
    let modes = [
        ("builtin-read", 0),
        ("builtin-kept", 0),
        ("mcp-read", 0),
        ("mcp-kept", 0),
        ("mcp-died-shown", 0),
    ];
    check(ProviderKind::Claude, &modes).await;
    check(ProviderKind::Codex, &modes).await;
}
