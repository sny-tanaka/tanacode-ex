#!/bin/sh
# 書き換えた cask をコミットして、tap に push します（.github/workflows/homebrew.yml が使う）。
#
#   ./scripts/push-cask.sh <版> <tap のフォルダ>
#
# 環境変数: GH_TOKEN と APP_SLUG（tap に書き込む GitHub App）
#
# 上書きの push はしないので、書き換えている間に tap が進んでいたら断られます。
set -eu

stop() {
  printf '%s\n' "::error::$1" >&2
  exit 1
}

[ "$#" = 2 ] || stop '使い方: ./scripts/push-cask.sh <版> <tap のフォルダ>'
VERSION="$1"
TAP="$2"
CASK=Casks/tanacode-ex.rb
cd "$TAP"
if [ -z "$(git status --porcelain)" ]; then
  printf '%s\n' "cask はもう ${VERSION} です。push する物はありません"
  exit 0
fi
USER_ID="$(gh api "/users/${APP_SLUG}[bot]" --jq .id)"
git config user.name "${APP_SLUG}[bot]"
git config user.email "${USER_ID}+${APP_SLUG}[bot]@users.noreply.github.com"
git add -- "$CASK"
git commit --quiet -m "tanacode-ex $VERSION"
# 1 つのコミットで、変わったのが cask 1 つだけであること。
[ "$(git diff --name-only HEAD~1 HEAD)" = "$CASK" ] || stop 'コミットに、cask のほかの物が入っています'
git push origin HEAD || stop 'push を断られました。tap がほかの更新で進んでいたら、流し直してください'
printf '%s\n' "tap の cask を ${VERSION} にしました"
