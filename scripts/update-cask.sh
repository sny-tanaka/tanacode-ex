#!/bin/sh
# Homebrew の tap の cask（Casks/tanacode-ex.rb）を、公開した版にします（.github/workflows/homebrew.yml が使う）。
#
#   ./scripts/update-cask.sh <版> <zip の SHA-256> <tap のフォルダ>
#
# - cask がまだ無ければ、packaging/homebrew/tanacode-ex.rb から作ります。
# - もうあれば、version と sha256 の行だけを書き換えます。古い版には戻しません。
# - ほかのファイルには触りません。同じ tap の別のアプリ（tanacode）の cask もあるので、変わった物が 1 つでなければ止まります。
# コミットと push はしません。変わった物が無ければ、何も書かずに終わります。
set -eu

stop() {
  printf '%s\n' "::error::$1" >&2
  exit 1
}

[ "$#" = 3 ] || stop '使い方: ./scripts/update-cask.sh <版> <zip の SHA-256> <tap のフォルダ>'
VERSION="$1"
SHA256="$2"
TAP="$3"
ROOT_DIR="$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)"
SOURCE="$ROOT_DIR/packaging/homebrew/tanacode-ex.rb"
CASK=Casks/tanacode-ex.rb
printf '%s\n' "$VERSION" | grep -Eqx '[0-9]+\.[0-9]+\.[0-9]+' || stop "版は X.Y.Z の形にしてください: $VERSION"
printf '%s\n' "$SHA256" | grep -Eqx '[0-9a-f]{64}' || stop "SHA-256 は 64 字の 16 進にしてください: $SHA256"

cd "$TAP"
[ -d Casks ] && [ -d .git ] || stop "tap のフォルダではありません: $TAP"
[ -z "$(git status --porcelain)" ] || stop 'tap に、コミットしていない変更があります'

if [ -f "$CASK" ]; then
  CURRENT="$(sed -nE 's/^  version "([^"]*)"$/\1/p' "$CASK")"
  printf '%s\n' "$CURRENT" | grep -Eqx '[0-9]+\.[0-9]+\.[0-9]+' || stop "$CASK から今の版を読めません"
  NEWEST="$(printf '%s\n%s\n' "$CURRENT" "$VERSION" | sort -t . -k 1,1n -k 2,2n -k 3,3n | tail -n 1)"
  [ "$NEWEST" = "$VERSION" ] || stop "cask は ${CURRENT} で、${VERSION} より新しいです"
else
  printf '%s\n' "$CASK がまだ無いので、作ります"
  cp "$SOURCE" "$CASK"
fi

# version と sha256 の行が 1 つずつあることを確かめてから、その 2 行だけを書き換える。
for NAME in version sha256; do
  [ "$(grep -Ec "^  $NAME \"[^\"]*\"\$" "$CASK")" = 1 ] || stop "$CASK の $NAME の行が 1 つではありません"
done
WORK="$(mktemp)"
trap 'rm -f "$WORK"' EXIT
sed -E -e "s/^  version \"[^\"]*\"\$/  version \"$VERSION\"/" -e "s/^  sha256 \"[^\"]*\"\$/  sha256 \"$SHA256\"/" "$CASK" >"$WORK"
cat "$WORK" >"$CASK"
grep -Fqx "  version \"$VERSION\"" "$CASK" || stop "$CASK の version を書き換えられません"
grep -Fqx "  sha256 \"$SHA256\"" "$CASK" || stop "$CASK の sha256 を書き換えられません"

# 元（packaging/homebrew）と、版のほかも違っていれば知らせる。どちらを直すかは人が決める。
sed -E -e "s/^  version \"[^\"]*\"\$/  version \"$VERSION\"/" -e "s/^  sha256 \"[^\"]*\"\$/  sha256 \"$SHA256\"/" "$SOURCE" >"$WORK"
if ! cmp -s "$WORK" "$CASK"; then
  printf '%s\n' '::warning::tap の cask が、packaging/homebrew/tanacode-ex.rb と版のほかも違います（tap の方を使います）'
  diff "$WORK" "$CASK" || true
fi

CHANGED="$(git status --porcelain)"
case "$CHANGED" in
  '') printf '%s\n' "cask はもう ${VERSION} です" ;;
  " M $CASK" | "?? $CASK") printf '%s\n' "cask を ${VERSION} にしました" ;;
  *) stop "変わった物が $CASK だけではありません: $CHANGED" ;;
esac
