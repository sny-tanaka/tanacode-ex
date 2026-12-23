#!/bin/sh
# 公開した release の zip を取ってきて、SHA-256 を照らします（.github/workflows/homebrew.yml が使う）。
#
#   ./scripts/verify-published.sh <版>
#
# 合えば、標準出力に「sha256=…」の 1 行だけを出します。ほかの文は標準エラーに出します。
# 環境変数: GH_TOKEN（読むだけ）、GITHUB_REPOSITORY
set -eu

stop() {
  printf '%s\n' "::error::$1" >&2
  exit 1
}

[ "$#" = 1 ] || stop '使い方: ./scripts/verify-published.sh <版>'
VERSION="$1"
printf '%s\n' "$VERSION" | grep -Eqx '[0-9]+\.[0-9]+\.[0-9]+' || stop "版は X.Y.Z の形にしてください: $VERSION"
TAG="v$VERSION"
ZIP_NAME="tanacode-ex-$VERSION-mac-arm64.zip"
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT

# 下書きはタグでは引けないので、ここで止まる。
gh api "repos/$GITHUB_REPOSITORY/releases/tags/$TAG" >"$WORK/release.json" || stop "$TAG の公開済みの release がありません"
STATE="$(jq -r '"\(.draft) \(.prerelease)"' "$WORK/release.json")"
[ "$STATE" = 'false false' ] || stop "$TAG は、ふつうに公開した release ではありません"
# あとから変えられる release は、中身が替わると cask の SHA-256 と合わなくなり、入れられなくなる（publish-release.sh も失敗にする）。
[ "$(jq -r .immutable "$WORK/release.json")" = true ] \
  || stop "$TAG は、あとから変えられる release です。immutable releases を有効にして、次の版で出し直してください"
DIGEST="$(jq -r --arg name "$ZIP_NAME" '.assets[] | select(.name == $name) | .digest' "$WORK/release.json")"

ADDRESS="https://github.com/$GITHUB_REPOSITORY/releases/download/$TAG"
for NAME in "$ZIP_NAME" SHA256SUMS.txt; do
  curl -fsSL --retry 3 -o "$WORK/$NAME" "$ADDRESS/$NAME" || stop "$NAME を取れません"
done
SHA256="$(shasum -a 256 "$WORK/$ZIP_NAME" | cut -d ' ' -f 1)"
printf '%s\n' "$SHA256" | grep -Eqx '[0-9a-f]{64}' || stop 'zip の SHA-256 を計算できませんでした'
[ "$(cat "$WORK/SHA256SUMS.txt")" = "$SHA256  $ZIP_NAME" ] || stop 'zip の SHA-256 が SHA256SUMS.txt と合いません'
[ "$DIGEST" = "sha256:$SHA256" ] || stop 'zip の SHA-256 が、GitHub の控えと合いません'
printf '%s\n' "公開した zip を照らしました: $SHA256" >&2
printf 'sha256=%s\n' "$SHA256"
