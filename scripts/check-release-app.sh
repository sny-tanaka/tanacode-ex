#!/bin/sh
# 配る zip から出したアプリが、まっさらな Mac で起動して、落ちずに動き、ふつうに終了できるかを確かめます。
#
#   ./scripts/check-release-app.sh <zip か、入れた .app> <記録を置くフォルダ>
#
# cask で入れた .app を渡すと、zip から出すのと印を付けるのを飛ばし、印が外れていることを見ます。
#
# アプリを本当に起動するので、GitHub Actions のまっさらなランナーで使う物です。アプリのデータがもうある Mac では、
# 使っている人のデータに触れないよう、起動する前に止まります。
#
# 見る物: zip から出したアプリの署名・公証の票・Gatekeeper の判定（ダウンロードの印を付けた状態で）、窓が出ること、
# CEF の子プロセスが起きること、決めた時間落ちないこと、終了を頼むと 0 で終わること、落ちた記録が無いこと。
# 見られない物: ダウンロードの印（quarantine）が付いたままの、初めての起動。macOS が確認の窓を出し、人が押すまで進まないので、
# 判定（spctl と syspolicy_check）だけを印の付いた状態で見て、起動の前に印を外す。cask で入れたときは、cask が印を外すので
# この形で起動する（Homebrew は印を付ける）。zip を自分で開いた人の初めての起動は、確かめられていない。
# ほかに、ログインやキーの要る機能、カメラとマイクも見ていない。
set -eu

if [ "$#" != 2 ] || [ ! -e "$1" ]; then
  printf '%s\n' '使い方: ./scripts/check-release-app.sh <zip か、入れた .app> <記録を置くフォルダ>' >&2
  exit 2
fi
ROOT_DIR="$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)"
TARGET="$(CDPATH= cd -- "$(dirname -- "$1")" && pwd)/$(basename -- "$1")"
mkdir -p "$2"
RECORDS="$(CDPATH= cd -- "$2" && pwd)"

DATA="$HOME/Library/Application Support/tanacode-ex"
CRASHES="$HOME/Library/Logs/DiagnosticReports"
# 窓が出るまでと、出てから落ちずに動くのを見る長さ、終わるのを待つ長さ、終わったあとにアプリの起こした brew を待つ長さ（秒）。
START_LIMIT=120
RUN_SECONDS=45
QUIT_LIMIT=60
LEFT_LIMIT=300

if [ "${GITHUB_ACTIONS:-}" != true ]; then
  printf '%s\n' 'アプリを起動して終わらせるので、GitHub Actions のランナーの外では動かしません。' >&2
  exit 1
fi
if [ -e "$DATA" ]; then
  printf '%s\n' "アプリのデータがもうあるので、起動しません: $DATA" >&2
  exit 1
fi

WORK="$(mktemp -d "${TMPDIR:-/tmp}/tanacode-ex-check.XXXXXX")"
PID=''
FINISHED=0
finish() {
  CODE=$?
  # アプリと子プロセスを残さない。アプリが先に終わっていても、子が残っていることがある。ここで起こした組だけを止める。
  if [ -n "$PID" ]; then
    kill -9 -- "-$PID" 2>/dev/null || true
  fi
  rm -rf "$WORK"
  if [ "$FINISHED" = 0 ] && [ "$CODE" = 0 ]; then
    CODE=1
  fi
  exit "$CODE"
}
trap finish EXIT
trap 'exit 1' HUP INT TERM

stop() {
  printf '✗ %s\n' "$1" >&2
  screencapture -x "$RECORDS/failed.png" 2>/dev/null || true
  if [ -s "$RECORDS/app.log" ]; then
    printf '%s\n' 'アプリの出力の終わり:' >&2
    tail -n 40 "$RECORDS/app.log" >&2
  fi
  exit 1
}
ok() {
  printf '✓ %s\n' "$1"
}

swiftc -O -o "$WORK/app-probe" "$ROOT_DIR/scripts/app-probe.swift"

if [ -d "$TARGET" ]; then
  # もう入れたアプリ（cask で入れた物）。cask が、ダウンロードの印を外してあること。
  APP="$TARGET"
  MARKED="$(find "$APP" -xattrname com.apple.quarantine | head -n 3)"
  [ -z "$MARKED" ] || stop "ダウンロードの印が残っています: $MARKED"
else
  ditto -x -k "$TARGET" "$WORK/unzipped"
  APP="$WORK/unzipped/tanacode-ex.app"
  [ -d "$APP" ] || stop 'zip の中に tanacode-ex.app がありません'
  # ブラウザでダウンロードして開いたときと同じ印を、全部のファイルに付けてから判定する。
  xattr -r -w com.apple.quarantine "0081;$(printf '%x' "$(date +%s)");Safari;$(uuidgen)" "$APP"
fi
codesign --verify --deep --strict "$APP" || stop '署名が壊れています'
xcrun stapler validate "$APP" >/dev/null || stop '公証の票が付いていません'
GATEKEEPER="$(spctl -a -vv "$APP" 2>&1)" || stop "Gatekeeper が通しません: $GATEKEEPER"
case "$GATEKEEPER" in
  *'source=Notarized Developer ID'*) ;;
  *) stop "公証済みと見なされません: $GATEKEEPER" ;;
esac
syspolicy_check distribution "$APP" || stop '配れる形ではありません（syspolicy_check）'
if [ -d "$TARGET" ]; then
  ok 'ダウンロードの印が外れていて、公証済みとして通りました'
else
  ok 'ダウンロードの印が付いた状態で、公証済みとして通りました'
  xattr -r -d com.apple.quarantine "$APP"
fi

# アプリとその子だけの組（プロセスグループ。番号はアプリの PID と同じ）で起こす。
set -m
"$APP/Contents/MacOS/tanacode-ex" >"$RECORDS/app.log" 2>&1 &
PID=$!
set +m
alive() {
  kill -0 "$PID" 2>/dev/null
}
# 子プロセス（Contents/Frameworks の Helper）の数。
helpers() {
  { pgrep -P "$PID" -f 'tanacode-ex Helper' || true; } | wc -l | tr -d ' '
}

WAITED=0
until [ "$("$WORK/app-probe" windows "$PID")" -gt 0 ] && [ "$(helpers)" -gt 0 ]; do
  alive || stop '窓が出る前に終わりました'
  [ "$WAITED" -lt "$START_LIMIT" ] \
    || stop "${START_LIMIT} 秒待っても起動が終わりません（窓 $("$WORK/app-probe" windows "$PID")・CEF の子プロセス $(helpers)）"
  sleep 1
  WAITED=$((WAITED + 1))
done
ok "窓と CEF の子プロセスが出ました（約 ${WAITED} 秒）"

WAITED=0
while [ "$WAITED" -lt "$RUN_SECONDS" ]; do
  sleep 1
  alive || stop "起動して ${WAITED} 秒で終わりました"
  WAITED=$((WAITED + 1))
done
[ "$("$WORK/app-probe" windows "$PID")" -gt 0 ] || stop '動いている間に窓が消えました'
[ "$(helpers)" -gt 0 ] || stop '動いている間に CEF の子プロセスが消えました'
[ -f "$DATA/tanacode.db" ] || stop 'データのファイル（tanacode.db）ができていません'
# 画面の写し。撮れなくても（画面の録画の許可が無いなど）、確かめは続ける。
screencapture -x "$RECORDS/running.png" 2>/dev/null || true
ok "${RUN_SECONDS} 秒、落ちずに動きました（CEF の子プロセス $(helpers)）"

HELPER_PIDS="$(pgrep -P "$PID" -f 'tanacode-ex Helper' | tr '\n' ' ')"
"$WORK/app-probe" quit "$PID" || stop '終了を頼めませんでした'
WAITED=0
while alive; do
  [ "$WAITED" -lt "$QUIT_LIMIT" ] || stop "終了を頼んで ${QUIT_LIMIT} 秒待っても終わりません"
  sleep 1
  WAITED=$((WAITED + 1))
done
QUIT_CODE=0
wait "$PID" || QUIT_CODE=$?
[ "$QUIT_CODE" = 0 ] || stop "終了のコードが $QUIT_CODE でした"
sleep 2
for HELPER_PID in $HELPER_PIDS; do
  if kill -0 "$HELPER_PID" 2>/dev/null; then
    stop 'アプリが終わったあとも、CEF の子プロセスが残っています'
  fi
done
ok "ふつうに終わりました（約 ${WAITED} 秒）"

# cask で入れたアプリは、起動すると自分で brew（update など）を起こし、アプリが終わっても brew は続く。途中で切ると、
# このあとの brew が落ちうるので、終わるのを待つ。同じ組に残っている物が、アプリの起こした物。
WAITED=0
while LEFT="$(pgrep -l -g "$PID")"; do
  if [ "$WAITED" -ge "$LEFT_LIMIT" ]; then
    kill -9 -- "-$PID" 2>/dev/null || true
    printf '%s\n' "::warning::アプリの起こしたプロセスが、アプリが終わって ${LEFT_LIMIT} 秒たっても続いていたので、止めました:" "$LEFT"
    sleep 1
    break
  fi
  sleep 1
  WAITED=$((WAITED + 1))
done
[ "$WAITED" = 0 ] || printf '%s\n' "アプリの起こしたプロセスが終わるのを、約 ${WAITED} 秒待ちました"

if [ -d "$CRASHES" ] && find "$CRASHES" -name 'tanacode-ex*' | grep -q .; then
  find "$CRASHES" -name 'tanacode-ex*' -exec cp {} "$RECORDS/" \;
  stop '落ちた記録があります'
fi
ok '落ちた記録はありません'
FINISHED=1
