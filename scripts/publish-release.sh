#!/bin/sh
# 確かめ終えた zip を、GitHub の release に下書きで置き、点検してから公開します（.github/workflows/release.yml が使う）。
#
#   ./scripts/publish-release.sh <版> <コミット> <zip と SHA256SUMS.txt のあるフォルダ>
#
# 環境変数: GH_TOKEN（contents: write）、GITHUB_REPOSITORY、NOTES（説明の先頭に足す変更点。Markdown。空でもよい）、
#   IMMUTABLE_RELEASES（リポジトリの変数。immutable releases を有効にしたら enabled にする）
#
# - タグは、公開したときに GitHub がそのコミットに付けます。途中で失敗しても、タグは残りません。
# - 公開した release は、添付もタグも変えられません（immutable releases）。だから公開の前に点検し、合わなければ止まります。
# - 点検した下書きの ID を指して公開します。タグで選ぶと、同じタグの下書きが 2 つあるときに、別の物を公開しうるためです。
set -eu

stop() {
  printf '%s\n' "::error::$1" >&2
  exit 1
}

[ "$#" = 3 ] || stop '使い方: ./scripts/publish-release.sh <版> <コミット> <フォルダ>'
VERSION="$1"
COMMIT="$2"
FOLDER="$3"
printf '%s' "$VERSION" | grep -Eq '^[0-9]+\.[0-9]+\.[0-9]+$' || stop "版は X.Y.Z の形にしてください: $VERSION"
printf '%s' "$COMMIT" | grep -Eq '^[0-9a-f]{40}$' || stop "コミットは 40 字で渡してください: $COMMIT"
# 公開した物があとから差し替えられないこと（immutable releases）。今の設定は、ワークフローの token では読めない
# （管理の権限が要る）ので、設定した人がリポジトリの変数で知らせた物を見る。公開したあとに、本当にそうなったかも見る。
[ "${IMMUTABLE_RELEASES:-}" = enabled ] || stop \
  'immutable releases を有効にしたかが分かりません。リポジトリの設定で有効にしてから、変数 IMMUTABLE_RELEASES を enabled にしてください'
REPO="$GITHUB_REPOSITORY"
export TAG="v$VERSION"
ZIP_NAME="tanacode-ex-$VERSION-mac-arm64.zip"
cd "$FOLDER"

# 渡されたファイルが、決めた 2 つだけで、SHA-256 が合うこと。
FILES="$(ls -A | sort | tr '\n' ' ')"
[ "$FILES" = "SHA256SUMS.txt $ZIP_NAME " ] || stop "置く物が違います: $FILES"
SHA256="$(sha256sum "$ZIP_NAME" | cut -d ' ' -f 1)"
[ "$(cat SHA256SUMS.txt)" = "$SHA256  $ZIP_NAME" ] || stop 'zip の SHA-256 が SHA256SUMS.txt と合いません'
SUMS_SHA256="$(sha256sum SHA256SUMS.txt | cut -d ' ' -f 1)"

WORK="$(mktemp -d)"
# 最後まで行かずに終わったら、0 で終わらない。
FINISHED=0
finish() {
  CODE=$?
  rm -rf "$WORK"
  if [ "$FINISHED" = 0 ] && [ "$CODE" = 0 ]; then
    CODE=1
  fi
  exit "$CODE"
}
trap finish EXIT

# このタグの release（下書きも）を「ID 下書きか」の行で出す。
releases() {
  gh api --paginate "repos/$REPO/releases" --jq '.[] | select(.tag_name == env.TAG) | "\(.id) \(.draft)"'
}
# 聞けなかったときに「タグは無い」と取り違えないよう、先に変数で受ける（失敗ならここで止まる）。
SAME_TAG="$(gh api "repos/$REPO/git/matching-refs/tags/$TAG" --jq '.[] | select(.ref == "refs/tags/" + env.TAG) | .ref')"
[ -z "$SAME_TAG" ] || stop "$TAG のタグがもうあります。版を上げてください"
releases >"$WORK/before"
while read -r ID DRAFT; do
  [ "$DRAFT" = true ] || stop "$TAG はもう公開済みです。版を上げてください"
  # 前の失敗した回の残り。このタグの下書きを作るのは、このスクリプトだけ。
  printf '%s\n' "前の回が残した下書きを消します: $ID"
  gh api -X DELETE "repos/$REPO/releases/$ID"
done <"$WORK/before"

# 説明。変更点、ダウンロード、GitHub が作る PR の一覧、SHA-256 の順。
{
  if [ -n "${NOTES:-}" ]; then
    printf '%s\n\n' "$NOTES"
  fi
  cat <<EOF
## ダウンロード / Download

Apple silicon（M1 以降）の Mac と macOS 13 以降で動きます。Apple の Developer ID で署名し、公証済みです。
Requires a Mac with Apple silicon and macOS 13 or later. Signed with Developer ID and notarized by Apple.

- Homebrew: \`brew install --cask sny-tanaka/tanacode/tanacode-ex\`（公開のあと、使えるようになるまで少しかかります / available shortly after the release）
- zip: \`$ZIP_NAME\`

<details>
<summary>PR の一覧 / Pull requests</summary>

EOF
  gh api "repos/$REPO/releases/generate-notes" -f tag_name="$TAG" -f target_commitish="$COMMIT" --jq .body
  cat <<EOF

</details>

SHA-256: \`$SHA256\`
EOF
} >"$WORK/notes.md"

gh release create "$TAG" "$ZIP_NAME" SHA256SUMS.txt --repo "$REPO" --draft --target "$COMMIT" --title "$TAG" \
  --notes-file "$WORK/notes.md"

# 下書きの点検。作った直後は一覧に出ないことがあるので、少し待って読み直す。
ATTEMPT=1
while :; do
  releases >"$WORK/after"
  [ "$(wc -l <"$WORK/after" | tr -d ' ')" = 0 ] || break
  [ "$ATTEMPT" -lt 6 ] || stop '作った下書きが見つかりません'
  ATTEMPT=$((ATTEMPT + 1))
  sleep 5
done
[ "$(wc -l <"$WORK/after" | tr -d ' ')" = 1 ] || stop "$TAG の下書きが 1 つではありません"
read -r ID DRAFT <"$WORK/after"
[ "$DRAFT" = true ] || stop '作った物が下書きになっていません'
# 添付の名前と、GitHub が受け取った中身の SHA-256。
assets() {
  gh api "repos/$REPO/releases/$ID" --jq '.assets | sort_by(.name)[] | "\(.name) \(.state) \(.digest)"'
}
EXPECTED="SHA256SUMS.txt uploaded sha256:$SUMS_SHA256
$ZIP_NAME uploaded sha256:$SHA256"
ASSETS="$(assets)"
[ "$ASSETS" = "$EXPECTED" ] || stop "下書きの添付が、作った物と合いません: $ASSETS"
printf '%s\n' "下書きの点検: 問題ありません（${ID}）"

gh api -X PATCH "repos/$REPO/releases/$ID" -f tag_name="$TAG" -f target_commitish="$COMMIT" -F draft=false \
  -f make_latest=true >/dev/null || printf '%s\n' '::warning::公開の返事がエラーでした。今の状態を読み直して確かめます'

# 公開の確かめ。タグが指すコミットと、最新の release と、添付。
ATTEMPT=1
while :; do
  STATE="$(gh api "repos/$REPO/releases/tags/$TAG" --jq '"\(.id) \(.draft)"' 2>/dev/null || true)"
  LATEST="$(gh api "repos/$REPO/releases/latest" --jq .tag_name 2>/dev/null || true)"
  TAGGED="$(gh api "repos/$REPO/commits/$TAG" --jq .sha 2>/dev/null || true)"
  if [ "$STATE" = "$ID false" ] && [ "$LATEST" = "$TAG" ] && [ "$TAGGED" = "$COMMIT" ]; then
    break
  fi
  [ "$ATTEMPT" -lt 6 ] \
    || stop "公開を確かめられません（release: ${STATE:-無し}・最新: ${LATEST:-無し}・タグのコミット: ${TAGGED:-無し}）"
  ATTEMPT=$((ATTEMPT + 1))
  sleep 10
done
[ "$(assets)" = "$EXPECTED" ] || stop '公開した添付が、作った物と合いません'
IMMUTABLE="$(gh api "repos/$REPO/releases/$ID" --jq .immutable)"
[ "$IMMUTABLE" = true ] || stop \
  "公開しましたが、あとから変えられる形です。リポジトリの immutable releases を有効にしても、効くのは次の release からで、出した $TAG は変えられるままです。設定を有効にして、次の版で出し直してください。それまでは、$TAG の zip の SHA-256 が $SHA256 のままかを確かめてください"
printf '%s\n' "公開しました: https://github.com/$REPO/releases/tag/$TAG"
FINISHED=1
