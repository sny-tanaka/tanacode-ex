#!/bin/sh
# リリース PR の macOS の CI（ci.yml の check）を、自分の Mac で 1 回だけ動かします。
#
#   ./scripts/ci-on-own-mac.sh setup      最初に 1 回。管理者権限のない CI 専用のユーザーを作成し、Rust をインストール
#   ./scripts/ci-on-own-mac.sh run <番号>  リリース PR ごと。つなぐ → 1 つのジョブを実行 → 登録とファイルを削除
#   ./scripts/ci-on-own-mac.sh clear-cache 残したビルド結果を削除（次の run は最初からビルド）
#   ./scripts/ci-on-own-mac.sh remove     CI 専用のユーザーを、残したビルド結果ごと削除
#
# 普段のユーザーで実行します。gh のログイン（リポジトリの管理者）と、sudo のパスワードが必要です。
#
# 公開リポジトリのため、次のように守ります（理由と残る危険は docs/release.md）。
# - 常駐させない。--ephemeral で登録し、1 つのジョブが終わると GitHub が登録を外す。
# - 登録用のトークンは普段のユーザーの gh で取得し、その場で使い切る。画面にもファイルにも残さず、引数にも書かない。
# - ジョブは CI 専用のユーザーで動かす。gh のログイン・SSH の鍵・キーチェーンは渡さない。
# - 指定した PR の、確認したコミット以外のジョブが届いたら、何も動かさずにランナーごと停止する。
# - 公開されるログに、普段のユーザー名と Mac の名前を出さない。
set -eu

LABEL=tanacode-ex-release
CI_USER=tanacodeci
CI_HOME="/Users/$CI_USER"
# Homebrew の cmake と ninja は、CI 専用のユーザーからも使える。
CI_PATH="$CI_HOME/.cargo/bin:/opt/homebrew/bin:/usr/bin:/bin:/usr/sbin:/sbin"
SCRIPTS="$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)"
. "$SCRIPTS/own-mac-common.sh"

# CI 専用のユーザーで動かす。
as_ci() {
  as_user "$CI_USER" PATH="$CI_PATH" "$@"
}

# 依存ライブラリのビルド結果を、CI 専用のユーザーのフォルダに最新の 1 つだけ残す（$CACHE/saved）。
# ビルドは写し（$CACHE/live）で行い、最後まで終わったときだけ入れ替える。途中で止めた回の物は残らない。
# パスを毎回同じにするのは、CMake などがビルド結果に絶対パスを書くため。
CACHE="$CI_HOME/build-cache"
TARGET="$CACHE/live/target"

# 前回のビルド結果を使う準備をする。コンパイラなどが前回と違うときは削除し、最初からビルドする。Cargo.toml と
# Cargo.lock の変更は、cargo が見分けて、変わったライブラリだけをビルドし直す。
prepare_cache() {
  # --sdk を省くと、Xcode を使う Mac でも Command Line Tools の SDK が選ばれ、バージョンの取得に失敗することがある。
  KEY="$(as_ci sh -c 'cd && rustc -vV && xcrun clang --version && xcrun --sdk macosx --show-sdk-version && cmake --version')" ||
    stop 'コンパイラのバージョンを確かめられませんでした'
  # cp -c は APFS の複製。ディスクを二重に使わない。-p で更新時刻も保つ（cargo が変更の有無を見るため）。
  as_ci sh -c 'mkdir -p "$1" && cd "$1" && rm -rf live || exit 1
    if [ -d saved ] && [ "$(cat saved/key)" = "$2" ] && cp -cRp saved live; then
      echo "前回のビルド結果を使います"
    else
      rm -rf saved live && mkdir live && echo "使えるビルド結果がないため、最初からビルドします"
    fi' sh "$CACHE" "$KEY"
}

# ビルド結果を入れ替える。check が成功したときと、失敗と確定したときに呼ぶ。失敗でも残すのは、直したあとに最初から
# ビルドし直さないため。cargo はコンパイルが済んだ物だけに印を付けるので、作りかけの物は使われない。
# tanacode-ex 自身の物は残さない。毎回コンパイルとテストをやり直すので、前回の結果で合格にはならない。
save_cache() {
  as_ci CARGO_TARGET_DIR="$TARGET" sh -c 'cd "$1" && cargo clean --quiet --package tanacode-ex || exit 1
    cd "$2" && SIZE="$(du -sk live/target | cut -f 1)" && [ -n "$SIZE" ] || exit 1
    # base は、最初からビルドして成功したときの大きさ。使わなくなったバージョンの物が増え、1.5 倍を超えたら作り直す。
    [ -f live/base ] || [ "$4" != success ] || echo "$SIZE" >live/base
    if [ -f live/base ] && [ "$SIZE" -gt $(($(cat live/base) * 3 / 2)) ]; then
      rm -rf saved live
      echo "使わない物が増えたため、ビルド結果を削除しました。次は最初からビルドします"
      exit
    fi
    printf "%s\n" "$3" >live/key && rm -rf saved && mv live saved &&
      echo "次の実行のために、ビルド結果を残しました（$((SIZE / 1024 / 1024)) GB）"' \
    sh "$WORK/_work/tanacode-ex/tanacode-ex" "$CACHE" "$KEY" "$RESULT" || echo 'ビルド結果は残せませんでした'
}

clear_cache() {
  user_exists "$CI_USER" || stop "$CI_USER はありません"
  ! pgrep -u "$CI_USER" -f 'Runner\.Listener' >/dev/null || stop 'CI の実行中です。終わってから実行してください'
  sudo rm -rf "/Users/$CI_USER/build-cache"
  echo '残したビルド結果を削除しました。'
}

setup() {
  need_tools
  echo "CI 専用のユーザー ${CI_USER}（管理者権限なし）を作成し、そのユーザーに Rust をインストールします。"
  sudo -v
  tell_dialog
  create_user "$CI_USER" 'tanacode CI' './scripts/ci-on-own-mac.sh remove'
  [ -d "$CI_HOME" ] || sudo createhomedir -c -u "$CI_USER" >/dev/null || true
  [ -d "$CI_HOME" ] || stop "$CI_HOME を作成できませんでした"
  sudo chown "$CI_USER:$CI_USER" "$CI_HOME"
  sudo chmod 700 "$CI_HOME"
  as_ci sh -c 'cd && { [ -x .cargo/bin/rustup ] ||
    { curl -fsSL https://sh.rustup.rs -o rustup-init.sh &&
      sh rustup-init.sh -y --profile minimal -c clippy -c rustfmt && rm rustup-init.sh; }; }'
  as_ci sh -c 'cd && rustc --version && cargo clippy --version && cmake --version | head -n 1 && ninja --version'
  warn_visible_home "$CI_USER"
  echo '準備ができました。'
}

# ジョブを受け取った直後、最初の手順の前に、CI 専用のユーザーで動く台本。失敗すると止まる。
write_guard() {
  as_ci sh -c 'cat > "$1" && chmod 700 "$1"' sh "$1" <<'GUARD'
#!/bin/bash
# 確認したコミットのジョブでなければ、ランナーごと停止する。フォークの PR はワークフローを書き換えられるため、
# ワークフローの側の条件だけには頼らない。always() の付いた手順も動かないよう、終了コードを返すだけにしない。
for NAME in "$HIDE_USER" "$HIDE_HOST"; do
  [ "${#NAME}" -lt 3 ] || echo "::add-mask::$NAME"
done
if [ "$GITHUB_REPOSITORY" = "$WANT_REPO" ] && [ "$GITHUB_EVENT_NAME" = pull_request ] &&
  [ "$GITHUB_WORKFLOW" = ci ] && [ "$GITHUB_JOB" = check ] &&
  /usr/bin/python3 -I - "$GITHUB_EVENT_PATH" <<'PY'; then
import json, os, sys

pull = json.load(open(sys.argv[1], encoding="utf-8"))["pull_request"]
head = pull["head"]
want = [int(os.environ["WANT_PR"]), os.environ["WANT_SHA"], os.environ["WANT_REPO"]]
sys.exit([pull["number"], head["sha"], (head["repo"] or {}).get("full_name")] != want)
PY
  echo '確認したコミットのジョブです'
  exit 0
fi
echo '::error::確認したコミットのジョブではないため、停止します'
pkill -KILL -u "$(id -u)" -f 'Runner\.(Worker|Listener)'
exit 1
GUARD
}

run() {
  PR="$1"
  printf '%s' "$PR" | grep -Eq '^[0-9]+$' || stop 'PR の番号を指定してください（例: ./scripts/ci-on-own-mac.sh run 44）'
  need_tools
  user_exists "$CI_USER" || stop '先に ./scripts/ci-on-own-mac.sh setup を実行してください'

  # 1. PR と、待っているジョブを確かめる。
  STATE="$(gh api "repos/$REPO/pulls/$PR" --jq '"\(.state) \(.base.ref) \(.head.repo.full_name) \(.head.sha)"')"
  SHA="${STATE##* }"
  [ "$STATE" = "open develop $REPO $SHA" ] || stop "このリポジトリのブランチから develop への、開いている PR ではありません: $STATE"
  RUN="$(gh api "repos/$REPO/actions/workflows/ci.yml/runs?event=pull_request&head_sha=$SHA&per_page=1" \
    --jq '.workflow_runs[0].id // empty')"
  [ -n "$RUN" ] || stop 'この PR の CI の実行がありません'
  WAITING="$(gh api "repos/$REPO/actions/runs/$RUN/jobs" \
    --jq ".jobs[] | select(.name == \"check\" and .status == \"queued\" and .labels == [\"$LABEL\"]) | .id")"
  [ -n "$WAITING" ] || stop "この PR に、自分の Mac を待っている check がありません: https://github.com/$REPO/actions/runs/$RUN"

  gh api "repos/$REPO/pulls/$PR" --jq '"PR #\(.number) \(.title)（\(.user.login)、\(.head.sha[0:7])）"'
  echo "この PR のコードを、この Mac の $CI_USER で実行します。"
  tell_host ' 1 回だけ'
  keep_sudo

  # 2. ランナーを取得し、SHA-256 を確かめて、CI 専用のユーザーの新しいフォルダに展開する。
  RESULT=''
  DOWNLOAD="$(mktemp -d)"
  NAME="release-$PR-$(date +%s)"
  WORK="$CI_HOME/runner-$NAME"
  trap finish EXIT
  trap 'exit 130' INT TERM HUP
  fetch_runner "$DOWNLOAD"
  as_ci mkdir -m 700 "$WORK"
  as_ci tar -xzf - -C "$WORK" <"$DOWNLOAD/runner.tar.gz"
  write_guard "$WORK/guard.sh"
  as_ci sh -c 'cd && rustup update stable --no-self-update'
  prepare_cache

  # 3. 登録する。
  register_runner "$CI_USER" "$WORK" "$NAME" "$LABEL"

  # 4. 1 つのジョブを実行する。終わるまで Mac をスリープさせない。
  echo "実行します。経過: https://github.com/$REPO/actions/runs/$RUN"
  caffeinate -i sudo -H -u "$CI_USER" /usr/bin/env -i HOME="$CI_HOME" USER="$CI_USER" LOGNAME="$CI_USER" \
    SHELL=/bin/zsh PATH="$CI_PATH" LANG=en_US.UTF-8 ACTIONS_RUNNER_HOOK_JOB_STARTED="$WORK/guard.sh" \
    CARGO_TARGET_DIR="$TARGET" WANT_REPO="$REPO" WANT_PR="$PR" WANT_SHA="$SHA" HIDE_USER="$(id -un)" HIDE_HOST="$HOST" \
    "$WORK/run.sh" || true
  # 結果が GitHub に反映されるまで、少し待つことがある。
  for TRY in 1 2 3 4 5 6; do
    RESULT="$(gh api "repos/$REPO/actions/runs/$RUN/jobs" --jq '.jobs[] | select(.name == "check") | .conclusion // .status')"
    case "$RESULT" in queued | in_progress) [ "$TRY" = 6 ] || sleep 5 ;; *) break ;; esac
  done
  echo "check の結果: $RESULT"
}

# 途中で止めたときも、登録・残ったプロセス・ファイルを片付ける。片付けの間は、Ctrl+C で止まらないようにする。
finish() {
  CODE=$?
  trap - EXIT
  trap '' INT TERM HUP
  set +e
  echo '片付けています'
  sudo pkill -KILL -u "$CI_USER"
  unregister_runner "$NAME"
  case "$RESULT" in success | failure) save_cache ;; esac
  sudo rm -rf "/Users/$CI_USER/runner-$NAME" "/Users/$CI_USER/build-cache/live"
  rm -rf "$DOWNLOAD"
  kill "$KEEP" 2>/dev/null
  exit "$CODE"
}

remove() {
  record_exists "$CI_USER" || stop "$CI_USER はありません"
  printf '%s' "$CI_USER とそのホームフォルダ（${CI_HOME}）を削除します。続けますか？ [y/N] "
  read -r ANSWER
  [ "$ANSWER" = y ] || stop '中止しました'
  tell_dialog
  delete_user "$CI_USER"
}

# CI 専用のユーザーから見えないフォルダにいると、切り替えたあとのコマンドが止まるため。
cd /
case "${1:-} $#" in
  'setup 1') setup ;;
  'run 2') run "$2" ;;
  'clear-cache 1') clear_cache ;;
  'remove 1') remove ;;
  *) stop '使い方: ./scripts/ci-on-own-mac.sh setup | run <PR の番号> | clear-cache | remove' ;;
esac
