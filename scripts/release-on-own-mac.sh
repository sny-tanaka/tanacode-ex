#!/bin/sh
# 配る zip のビルド・署名・公証（release.yml の build と sign）を自分の Mac で動かし、公開まで進めます。
#
#   ./scripts/release-on-own-mac.sh setup                 最初に 1 回。管理者権限のない専用のユーザーを 2 つ作成
#   ./scripts/release-on-own-mac.sh dry-run               試し。署名と公証まで行い、公開しない
#   ./scripts/release-on-own-mac.sh publish <変更点.md>     公開と Homebrew への反映まで行う。公開は取り消せない
#   ./scripts/release-on-own-mac.sh resume <実行の ID>      失敗または中止した実行を、終わっていないジョブからやり直す
#   ./scripts/release-on-own-mac.sh clean                 残ったファイルを削除（途中で電源が切れたときなど）
#   ./scripts/release-on-own-mac.sh remove                専用のユーザーを削除
#
# 普段のユーザーで実行します。gh のログイン（リポジトリの管理者）と、sudo のパスワードが必要です。
#
# 次のように守ります（理由と残る危険は docs/release.md）。
# - 署名の鍵は GitHub の環境 release から、署名のジョブだけに届く。この Mac には保存しておかない。
# - ビルドと署名は別のユーザーで動かす。依存ライブラリのコードは、署名のユーザーでは動かさない。
# - どちらのユーザーも、始める前と終わったあと（失敗や中止でも）にプロセスを停止し、ホームフォルダを空にする。
#   前回のビルド結果や CI のビルド結果は使わない。ソースは毎回 GitHub から取得する。
# - ランナーは常駐させず、起動した実行の、決めたジョブを 1 つ受け取るだけにする。ほかのジョブが届いたら、何も
#   動かさずにランナーごと停止する。
set -eu

BUILD_USER=tanacodebuild
SIGN_USER=tanacodesign
SCRIPTS="$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)"
. "$SCRIPTS/own-mac-common.sh"
AGAIN='./scripts/release-on-own-mac.sh'

# ジョブ $1 を動かすユーザー。
user_of() {
  case "$1" in
    build) echo "$BUILD_USER" ;;
    sign) echo "$SIGN_USER" ;;
  esac
}

# ジョブ $1 のユーザーで、残りの引数のコマンドを実行する。Homebrew の cmake と ninja は、ビルドだけが使う。
as_job() {
  JOB_USER="$(user_of "$1")"
  JOB_PATH=/usr/bin:/bin:/usr/sbin:/sbin
  [ "$1" != build ] || JOB_PATH="/Users/$JOB_USER/.cargo/bin:/opt/homebrew/bin:$JOB_PATH"
  shift
  as_user "$JOB_USER" PATH="$JOB_PATH" TMPDIR="/Users/$JOB_USER/tmp.noindex" "$@"
}

need_accounts() {
  for ACCOUNT in "$BUILD_USER" "$SIGN_USER"; do
    user_exists "$ACCOUNT" || stop "先に $AGAIN setup を実行してください"
    ! pgrep -u "$ACCOUNT" -f 'Runner\.Listener' >/dev/null || stop '別の実行が動いています。終わってから実行してください'
  done
}

# ユーザー $1 のプロセスをすべて停止し、ファイルを削除する。残ったら 1 を返す（停止できなくても、削除は行う）。
empty_account() {
  case "$1" in
    "$BUILD_USER" | "$SIGN_USER") ;;
    *) return 1 ;;
  esac
  EMPTY=0
  # 停止と同時に新しいプロセスが作られることがあるので、いなくなるまで繰り返す。macOS の常駐は自動で起動し直されるため、
  # 書き換えられない場所にある Apple の物は数えない。Z は、終わって消えるのを待っている物。
  for TRY in 1 2 3 4 5; do
    sudo pkill -KILL -u "$1" || true
    LEFT="$(pgrep -u "$1" | while read -r ID; do ps -o stat= -o comm= -p "$ID"; done |
      grep -Ev '^Z|^[^ ]+ +(/usr/libexec/|/usr/sbin/|/System/|/Library/Apple/)')" || LEFT=''
    [ -n "$LEFT" ] || break
    sleep 1
  done
  if [ -n "$LEFT" ]; then
    printf '%s\n' "$1 のプロセスを停止できませんでした:" "$LEFT" >&2
    EMPTY=1
  fi
  # ホームフォルダの外で、このユーザーが書き込める所。cron に登録があれば、あとで動き出さないように削除する。
  if sudo crontab -u "$1" -l >/dev/null 2>&1; then
    sudo crontab -u "$1" -r || EMPTY=1
  fi
  as_user "$1" sh -c 'cd /
    for NAME in DARWIN_USER_TEMP_DIR DARWIN_USER_CACHE_DIR DARWIN_USER_DIR; do
      FOLDER="$(getconf "$NAME")" && [ -n "$FOLDER" ] && find "$FOLDER" -mindepth 1 -delete
    done
    find /private/tmp /private/var/tmp -mindepth 1 -user "$USER" -delete' >/dev/null 2>&1 || true
  # 変更できない印（uchg）が付いた物は root でも削除できないので、先に外す。リンクの先に影響しないよう、本人の権限で行う。
  as_user "$1" chflags -R nouchg,nouappnd "/Users/$1" >/dev/null 2>&1 || true
  # Spotlight などが動くと、macOS がコンテナ（Library/Containers など）に管理用のファイルを作り、root でも削除できない。
  # 鍵もビルド結果もここには書かないので、決まった場所と名前のこのファイルと、空のフォルダだけは残ってもよい。
  # 連絡先の設定ファイル（com.apple.AddressBook.plist）も sudo で削除できないことがある（プライバシー保護が原因と推測）。
  # 鍵やビルド結果を書く場所ではない。sign は build のホームを読まず、sign のホームには build から書けないので、
  # build から sign へは何も渡らない。この 1 つも、通常のファイルなら残ってもよい。
  # macOS の常駐が削除の直後に設定を書き戻すことがあるので、何度か試す。
  for TRY in 1 2 3 4 5; do
    sudo rm -rf "/Users/$1" 2>/dev/null || true
    LEFT="$(sudo find "/Users/$1" \( ! -type d -o -name runner.noindex \) \
      ! \( -type f -path "/Users/$1/Library/Preferences/com.apple.AddressBook.plist" \) 2>/dev/null |
      grep -Ev "^/Users/$1/Library/((Group|Daemon) )?Containers/[^/]+/[.]com[.]apple[.]containermanagerd[.]metadata[.]plist\$" |
      head -n 5)"
    [ -n "$LEFT" ] || break
    sleep 1
  done
  if [ -n "$LEFT" ]; then
    printf '%s\n' "/Users/$1 のファイルを削除できませんでした:" "$LEFT" >&2
    EMPTY=1
  else
    # 上の例外で残った物は、残ったことが分かるように表示する。
    FOUND="$(sudo find "/Users/$1" ! -type d 2>/dev/null)" || true
    if [ -n "$FOUND" ]; then
      printf '%s\n' "$1 の次のファイルは、削除できないため残しました:" "$FOUND" >&2
      KEPT=1
    fi
  fi
  return "$EMPTY"
}

# 片付けに成功したときの表示。残したファイルがなければ $1 を出す。
report_cleaned() {
  if [ "$KEPT" = 0 ]; then
    echo "$1"
  else
    echo '上に表示したファイルを除いて、鍵とファイルは削除しました。'
  fi
}

setup() {
  need_tools
  echo "専用のユーザー ${BUILD_USER}（ビルド）と ${SIGN_USER}（署名）を作成します。どちらも管理者権限はありません。"
  sudo -v
  tell_dialog
  create_user "$BUILD_USER" 'tanacode build' "$AGAIN remove"
  create_user "$SIGN_USER" 'tanacode sign' "$AGAIN remove"
  for JOB in build sign; do
    empty_account "$(user_of "$JOB")" || stop '準備できませんでした'
    fresh_home "$JOB"
  done
  check_signing_tools
  as_job build sh -c 'cmake --version | head -n 1 && ninja --version' || stop "$BUILD_USER から cmake と ninja を使えません"
  warn_visible_home "$BUILD_USER"
  warn_visible_home "$SIGN_USER"
  clean_up || stop '専用のユーザーは作成できましたが、上の理由で準備を終えられません'
  echo "準備ができました。次に $AGAIN dry-run で試せます。"
}

# ジョブ $1 のユーザーに、新しいホームフォルダを用意する。security が設定とキーチェーンの一覧を書くフォルダも作成する。
# 名前が .noindex で終わるフォルダは、Spotlight の索引に入らない（公証のキーなどの中身を索引に残さないため）。
fresh_home() {
  sudo mkdir -p "/Users/$(user_of "$1")/Library"
  sudo chown "$(user_of "$1"):$(user_of "$1")" "/Users/$(user_of "$1")" "/Users/$(user_of "$1")/Library"
  sudo chmod 700 "/Users/$(user_of "$1")"
  as_job "$1" sh -c 'mkdir -p "$HOME/tmp.noindex" "$HOME/Library/Preferences" "$HOME/Library/Keychains"'
}

# ビルドが終わってから止まらないように、署名のユーザーで使う道具を先に確かめる。
check_signing_tools() {
  as_job sign sh -c 'cd && git --version && python3 -I -c "" && xcrun --find notarytool && xcrun --find stapler' >/dev/null ||
    stop "$SIGN_USER から署名と公証の道具を使えません。Xcode を一度開いて、準備を終わらせてください"
}

# ジョブを受け取った直後、最初の手順の前に、そのジョブのユーザーで動くスクリプト。失敗すると停止する。
write_guard() {
  as_job "$1" sh -c 'cat > "$HOME/guard.sh" && chmod 700 "$HOME/guard.sh"' <<'GUARD'
#!/bin/bash
# 起動した実行の、決めたジョブでなければ、ランナーごと停止する。フォークの PR はワークフローを書き換えられるため、
# ワークフローの側の条件だけには頼らない。always() の付いた手順も動かないよう、終了コードを返すだけにしない。
for NAME in "$HIDE_USER" "$HIDE_HOST"; do
  [ "${#NAME}" -lt 3 ] || echo "::add-mask::$NAME"
done
if [ "$GITHUB_REPOSITORY" = "$WANT_REPO" ] && [ "$GITHUB_EVENT_NAME" = workflow_dispatch ] &&
  [ "$GITHUB_RUN_ID" = "$WANT_RUN" ] && [ "$GITHUB_JOB" = "$WANT_JOB" ] && [ "$GITHUB_SHA" = "$WANT_SHA" ] &&
  [ "$GITHUB_WORKFLOW_REF" = "$WANT_REPO/.github/workflows/release.yml@refs/heads/develop" ]; then
  echo '起動した実行のジョブです'
  exit 0
fi
echo '::error::起動した実行のジョブではないため、停止します'
pkill -KILL -u "$(id -u)" -f 'Runner\.(Worker|Listener)'
exit 1
GUARD
}

# 引数のジョブを受け取る準備をする。
prepare() {
  need_tools
  need_accounts
  # 外部の人の PR がこの Mac を待つことがないように、リポジトリの設定が緩んでいたら使わない。
  [ "$(gh api "repos/$REPO" --jq .pull_request_creation_policy)" = collaborators_only ] ||
    stop 'リポジトリの設定で、PR を作成できる人が Collaborators only になっていません。戻してから実行してください'
  tell_host 'ジョブごとに 1 回ずつ'
  echo '終わるまで、この Mac の電源を切らないでください（自動ではスリープしません）。'
  keep_sudo
  STARTED="$(date +%s)"
  DOWNLOAD="$(mktemp -d)"
  trap finish EXIT
  trap 'exit 130' INT TERM HUP
  caffeinate -i -w $$ &
  clean_up || stop '前回のファイルが残っているため、始めません'
  CLEANED=0
  fetch_runner "$DOWNLOAD"
  for JOB in "$@"; do
    fresh_home "$JOB"
    as_job "$JOB" mkdir "/Users/$(user_of "$JOB")/runner.noindex"
    as_job "$JOB" tar -xzf - -C "/Users/$(user_of "$JOB")/runner.noindex" <"$DOWNLOAD/runner.tar.gz"
    write_guard "$JOB"
    case "$JOB" in
      build)
        # Rust も毎回新しくインストールする。
        as_job build sh -c 'cd && curl -fsSL https://sh.rustup.rs -o rustup-init.sh &&
          sh rustup-init.sh -y -q --profile minimal --default-toolchain stable && rustc --version'
        ;;
      sign) check_signing_tools ;;
    esac
  done
}

# 実行 $RUN のジョブ $1 の項目 $2。
job() {
  gh api "repos/$REPO/actions/runs/$RUN/jobs?per_page=100" --jq ".jobs[] | select(.name == \"$1\") | .$2 // empty"
}

run_url() {
  echo "https://github.com/$REPO/actions/runs/$RUN"
}

# ジョブ $1 を 1 つだけ受け取って実行し、成功しなければ停止する。片付けは呼び出した側で行う。
connect() {
  for TRY in 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20 21 22 23 24; do
    WAITING="$(job "$1" 'status + " " + (.labels | join(","))')" || WAITING=''
    [ "$WAITING" != "queued $LABEL-$1" ] || break
    [ "$TRY" != 24 ] || stop "$1 のジョブが、この Mac を待っていません（${WAITING:-ジョブなし}）: $(run_url)"
    sleep 5
  done
  NAME="$LABEL-$1"
  WORK="/Users/$(user_of "$1")"
  register_runner "$(user_of "$1")" "$WORK/runner.noindex" "$NAME" "$LABEL-$1"
  echo "$1 を実行します。経過: $(run_url)"
  as_job "$1" ACTIONS_RUNNER_HOOK_JOB_STARTED="$WORK/guard.sh" WANT_REPO="$REPO" WANT_RUN="$RUN" WANT_JOB="$1" \
    WANT_SHA="$SHA" HIDE_USER="$(id -un)" HIDE_HOST="$HOST" "$WORK/runner.noindex/run.sh" || true
  # 結果が GitHub に反映されるまで、少し待つことがある。
  for TRY in 1 2 3 4 5 6; do
    RESULT="$(job "$1" 'conclusion // .status')" || RESULT=''
    case "$RESULT" in '' | queued | in_progress) [ "$TRY" = 6 ] || sleep 5 ;; *) break ;; esac
  done
  # ここからは公開の途中かもしれないので、中止されても実行を取り消さない。
  [ "$1 $RESULT" != 'sign success' ] || ON_MAC=0
  unregister_runner "$NAME"
  NAME=''
  echo "$1 の結果: ${RESULT:-不明}"
  [ "$RESULT" = success ] || stop "$1 が成功しませんでした: $(run_url)"
}

# 実行 $RUN を、ジョブ $1 から最後まで進める。
follow() {
  case "$1" in
    build | sign)
      ON_MAC=1
      if [ "$1" = build ]; then
        connect build
        empty_account "$BUILD_USER" || stop 'build のあとの片付けができないため、署名へ進みません'
      fi
      connect sign
      echo "この Mac での作業は終わりました（$((($(date +%s) - STARTED) / 60)) 分）。"
      # 署名が終わると、GitHub の側は公開へ進む。片付けに失敗しても、公開の結果までは見届ける（終わるときにもう一度片付ける）。
      if clean_up; then
        report_cleaned '鍵とファイルは削除しました。'
        kill "$KEEP" 2>/dev/null || true
      else
        echo '片付けを終えられませんでした。最後にもう一度試します。' >&2
      fi
      ;;
  esac
  # publish と homebrew は GitHub の Linux のランナーで動く。中止しても、GitHub の側では続く。
  echo '残りは GitHub で進みます。この Mac の電源を切ってもかまいません。結果を待ちます。'
  for TRY in $(seq 240); do
    STATE="$(gh api "repos/$REPO/actions/runs/$RUN" --jq '"\(.status) \(.conclusion)"')" || STATE=''
    case "$STATE" in 'completed '*) break ;; esac
    sleep 15
  done
  [ "$STATE" = 'completed success' ] || stop "最後まで成功していません（${STATE:-不明}）: $(run_url)"
  if [ "$(job publish conclusion)" = success ]; then
    echo "公開と Homebrew への反映が終わりました: https://github.com/$REPO/releases/latest"
  else
    echo '試しは成功です。公開はしていません。できた zip は、3 日の間、次のコマンドで取得できます。'
    echo "  gh run download $RUN -R $REPO -n dist -D ~/Downloads/tanacode-ex-dry-run"
  fi
  # 最後まで成功したので、片付けに失敗しても、やり直しは案内しない。
  RUN=''
}

# develop の最新のコミットで release.yml を起動し、最後まで進める。$1 は試しか（true・false）、$2 は変更点のファイル。
start() {
  [ -f "$2" ] || [ "$2" = /dev/null ] || stop "変更点のファイルがありません: $2"
  SHA="$(gh api "repos/$REPO/commits/develop" --jq .sha)"
  VERSION="$(gh api -H 'Accept: application/vnd.github.raw' "repos/$REPO/contents/Cargo.toml?ref=$SHA" |
    awk -F '"' '/^version = / { print $2; exit }')"
  printf '%s' "$VERSION" | grep -Eq '^[0-9]+\.[0-9]+\.[0-9]+$' || stop 'develop の Cargo.toml からバージョンを読み込めません'
  gh api "repos/$REPO/commits/$SHA" --jq '"develop の最新: \(.sha[0:7]) \(.commit.message | split("\n")[0])"'
  if [ "$1" = true ]; then
    echo "バージョン ${VERSION} の試しです。Apple の公証まで行い、公開はしません。"
  else
    TAG="$(gh api "repos/$REPO/git/matching-refs/tags/v$VERSION" --jq ".[] | select(.ref == \"refs/tags/v$VERSION\") | .ref")"
    [ -z "$TAG" ] || stop "v${VERSION} は既に存在します。バージョンを上げてください"
    echo "バージョン ${VERSION} を公開します。公開したあとは取り消せません。署名が終わるまでは Ctrl+C で中止できます。"
    echo "変更点: ${2}（$(wc -l <"$2" | tr -d ' ') 行）"
  fi
  prepare build sign
  # ほかのジョブと重ならないように、待ち合わせのラベルを毎回変える。
  LABEL="mac-$(date +%s)-$(openssl rand -hex 4)"
  RUN="$(gh api -X POST -H 'X-GitHub-Api-Version: 2026-03-10' "repos/$REPO/actions/workflows/release.yml/dispatches" \
    -f ref=develop -f "inputs[version]=$VERSION" -f "inputs[dry_run]=$1" -f "inputs[mac]=$LABEL" \
    -F "inputs[notes]=@$2" --jq .workflow_run_id)"
  printf '%s' "$RUN" | grep -Eq '^[0-9]+$' || stop "起動した実行の ID を取得できません。https://github.com/$REPO/actions を確かめてください"
  ON_MAC=1
  for TRY in 1 2 3 4 5 6; do
    HEAD="$(gh api "repos/$REPO/actions/runs/$RUN" --jq .head_sha 2>/dev/null)" || HEAD=''
    [ -z "$HEAD" ] || break
    sleep 5
  done
  if [ "$HEAD" != "$SHA" ]; then
    gh api -X POST "repos/$REPO/actions/runs/$RUN/cancel" >/dev/null || true
    RUN=''
    ON_MAC=0
    stop '準備の間に develop が進んだため、中止しました。もう一度実行してください'
  fi
  follow build
}

# 実行 $1 を、成功していない最初のジョブからやり直す。コミット・バージョン・変更点・試しかどうかは、起動したときのまま。
resume() {
  printf '%s' "$1" | grep -Eq '^[0-9]+$' || stop "実行の ID を指定してください（例: $AGAIN resume 51691948836）"
  RUN="$1"
  STATE="$(gh api "repos/$REPO/actions/runs/$RUN" --jq '"\(.path) \(.event) \(.head_branch)"')"
  [ "$STATE" = '.github/workflows/release.yml workflow_dispatch develop' ] || stop "release の実行ではありません: $STATE"
  LABEL="$(job build 'labels[0]')"
  LABEL="${LABEL%-build}"
  case "$LABEL" in mac-*) ;; *) stop '自分の Mac で始めた実行ではありません' ;; esac
  for TRY in $(seq 60); do
    STATE="$(gh api "repos/$REPO/actions/runs/$RUN" --jq .status)" || STATE=''
    [ "$STATE" != completed ] || break
    [ "$TRY" != 1 ] || echo 'この実行がまだ終わっていないため、終わるのを待ちます（15 分まで）'
    [ "$TRY" != 60 ] || stop "まだ終わっていません: $(run_url)"
    sleep 15
  done
  FROM=''
  for JOB in build sign publish homebrew; do
    RESULT="$(job "$JOB" conclusion)"
    [ "$RESULT" = success ] || { FROM="$JOB" && break; }
  done
  case "$FROM $RESULT" in
    ' success' | 'publish skipped') stop "やり直すジョブがありません: $(run_url)" ;;
  esac
  SHA="$(gh api "repos/$REPO/actions/runs/$RUN" --jq .head_sha)"
  ID="$(job "$FROM" id)"
  echo "$FROM からやり直します: $(run_url)"
  case "$FROM" in
    build) prepare build sign ;;
    sign) prepare sign ;;
  esac
  gh api -X POST "repos/$REPO/actions/jobs/$ID/rerun" >/dev/null
  # やり直しが一覧に反映される前に、前の結果を読まないようにする。
  sleep 10
  follow "$FROM"
}

# 両方のユーザーを空にする。片方で失敗しても、もう片方は空にする。
clean_up() {
  CLEANED=1
  KEPT=0
  empty_account "$SIGN_USER" || CLEANED=0
  empty_account "$BUILD_USER" || CLEANED=0
  [ "$CLEANED" = 1 ]
}

# 途中で止めたときも、実行を取り消し、登録・残ったプロセス・鍵とファイルを片付ける。片付けの間は、Ctrl+C で止まらない。
finish() {
  CODE=$?
  trap - EXIT
  trap '' INT TERM HUP
  set +e
  # この Mac のジョブの途中なら、実行を取り消す（公開へは進まない）。失敗で終わっていれば、何も起きない。
  [ "$ON_MAC" = 0 ] || gh api -X POST "repos/$REPO/actions/runs/$RUN/cancel" >/dev/null 2>&1
  if [ "$CLEANED" = 0 ]; then
    echo '片付けています'
    if clean_up; then
      report_cleaned '鍵とファイルは、この Mac に残っていません。'
    else
      if sudo test -e "/Users/$SIGN_USER/runner.noindex"; then
        echo "署名の鍵が、この Mac に残っている可能性があります。Mac を再起動してから $AGAIN clean を実行してください" >&2
      else
        echo '署名の鍵を置いたフォルダは削除しましたが、上の物が残っています。' >&2
      fi
      CODE=1
    fi
  fi
  [ -z "$NAME" ] || unregister_runner "$NAME"
  rm -rf "$DOWNLOAD"
  kill "$KEEP" 2>/dev/null
  if [ "$CODE" = 130 ] && [ "$ON_MAC" = 0 ] && [ -n "$RUN" ]; then
    echo "待つのをやめました。GitHub の側では続いています: $(run_url)"
  elif [ "$CODE" != 0 ] && [ -n "$RUN" ]; then
    echo "終わっていないジョブからやり直すには: $AGAIN resume $RUN"
  fi
  exit "$CODE"
}

clean() {
  need_accounts
  sudo -v
  clean_up || stop '削除できませんでした'
  report_cleaned '残っていたファイルを削除しました。'
}

remove() {
  record_exists "$BUILD_USER" || record_exists "$SIGN_USER" || stop '専用のユーザーはありません'
  printf '%s' "$BUILD_USER と $SIGN_USER を削除します。続けますか？ [y/N] "
  read -r ANSWER
  [ "$ANSWER" = y ] || stop '中止しました'
  tell_dialog
  for ACCOUNT_NAME in "$BUILD_USER" "$SIGN_USER"; do
    ! record_exists "$ACCOUNT_NAME" || delete_user "$ACCOUNT_NAME"
  done
}

RUN=''
NAME=''
ON_MAC=0
CLEANED=0
KEPT=0
case "${1:-} $#" in
  'publish 2')
    # 下で / に移るので、先に絶対パスにする。
    case "$2" in /*) NOTES="$2" ;; *) NOTES="$PWD/$2" ;; esac
    ;;
esac
# 専用のユーザーから見えないフォルダにいると、切り替えたあとのコマンドが止まるため。
cd /
case "${1:-} $#" in
  'setup 1') setup ;;
  'dry-run 1') start true /dev/null ;;
  'publish 2') start false "$NOTES" ;;
  'resume 2') resume "$2" ;;
  'clean 1') clean ;;
  'remove 1') remove ;;
  *) stop "使い方: $AGAIN setup | dry-run | publish <変更点のファイル> | resume <実行の ID> | clean | remove" ;;
esac
