#!/bin/sh
# 書き換えた cask（コミット済み）で、tanacode-ex を実際に入れて起動し、消せるかを確かめます。次の順に流します。
#
#   ./scripts/check-cask.sh install <版> <tap のフォルダ>
#   ./scripts/check-cask.sh audit
#   ./scripts/check-cask.sh run <版> <記録を置くフォルダ>
#
# audit だけが GitHub の API に聞くので、token（HOMEBREW_GITHUB_API_TOKEN）は audit だけに渡します。アプリを動かす run には渡しません。
#
# Homebrew でアプリを入れて消すので、GitHub Actions のまっさらなランナーの外では動きません。
set -eu

stop() {
  printf '%s\n' "::error::$1" >&2
  exit 1
}

STEP="${1:-}"
case "$STEP $#" in
  'install 3' | 'audit 1' | 'run 3') ;;
  *) stop '使い方: ./scripts/check-cask.sh install <版> <tap のフォルダ> | audit | run <版> <記録を置くフォルダ>' ;;
esac
[ "${GITHUB_ACTIONS:-}" = true ] || stop 'アプリを入れて消すので、GitHub Actions のランナーの外では動かしません'
ROOT_DIR="$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)"
TAP=sny-tanaka/tanacode
CASK="$TAP/tanacode-ex"
APP=/Applications/tanacode-ex.app
export HOMEBREW_NO_AUTO_UPDATE=1 HOMEBREW_NO_ENV_HINTS=1 HOMEBREW_NO_ASK=1

install_cask() {
  VERSION="$1"
  TAP_FOLDER="$(CDPATH= cd -- "$2" && pwd)"
  [ ! -e "$APP" ] || stop "$APP がもうあります"
  # tap は手元のフォルダのコミットから写される（まだ push していない cask を確かめるため）。
  brew tap "$TAP" "$TAP_FOLDER"
  # 使う人に案内しているのと同じ入れ方。全部の名前で入れると、Homebrew はこの cask だけを信頼する。
  brew install --cask "$CASK"
  brew style --cask "$CASK"

  INSTALLED="$(plutil -extract CFBundleShortVersionString raw -o - "$APP/Contents/Info.plist")"
  [ "$INSTALLED" = "$VERSION" ] || stop "入ったアプリの版が $INSTALLED です"
  # アプリの更新が読む形で、自分の cask が「入っている」と出ること。
  SEEN="$(brew info --cask --json=v2 "$CASK" | jq -r '.casks[0] | "\(.full_token) \(.version) \(.installed)"')"
  [ "$SEEN" = "$CASK $VERSION $VERSION" ] || stop "brew info の返事が違います: $SEEN"
}

run_and_remove() {
  VERSION="$1"
  [ -z "${HOMEBREW_GITHUB_API_TOKEN:-}" ] || stop 'アプリを動かす段に、token を渡さないでください'
  # アプリが起こした brew（更新の確かめ）が終わるのも、この中で待つ。
  "$ROOT_DIR/scripts/check-release-app.sh" "$APP" "$2"

  brew uninstall --cask --zap "$CASK"
  [ ! -e "$APP" ] || stop 'アンインストールしても、アプリが残っています'
  # データの片付けは、公開した物の良し悪しではないので、知らせるだけにする。
  for FOLDER in "$HOME/Library/Application Support/tanacode-ex" "$HOME/Library/Caches/tanacode-ex"; do
    if [ -e "$FOLDER" ]; then
      printf '%s\n' "::warning::--zap のあとに残っています: $FOLDER"
    fi
  done
  printf '%s\n' "cask で入れて、起動して、消せました（${VERSION}）"
}

case "$STEP" in
  install) install_cask "$2" "$3" ;;
  audit) brew audit --cask --online "$CASK" ;;
  run) run_and_remove "$2" "$3" ;;
esac
