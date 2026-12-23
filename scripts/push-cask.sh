#!/bin/sh
# 書き換えた cask をコミットして、tap に push します（.github/workflows/homebrew.yml が使う）。
#
#   ./scripts/push-cask.sh <版> <tap のフォルダ> <入れて確かめた cask>
#
# 環境変数: GH_TOKEN と APP_SLUG（tap に書き込む GitHub App）
#
# 入れて確かめた cask と 1 字でも違えば止まります。上書きの push はしないので、確かめている間に tap が進んでいたら断られます。
set -eu

stop() {
  printf '%s\n' "::error::$1" >&2
  exit 1
}

[ "$#" = 3 ] || stop '使い方: ./scripts/push-cask.sh <版> <tap のフォルダ> <入れて確かめた cask>'
VERSION="$1"
TAP="$2"
TESTED="$3"
CASK=Casks/tanacode-ex.rb
cmp -s "$TESTED" "$TAP/$CASK" || stop '入れて確かめた cask と、push する cask が違います。流し直してください'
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
