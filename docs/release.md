# 配る zip を作る

配るのは Apple silicon 用の zip だけです。版は `Cargo.toml` の `version` で決まります。

ふだんは GitHub Actions で作って公開します。ワークフローが動かないときは、下の「手元で作る」で同じ物を作れます。

## GitHub Actions で公開する

`Cargo.toml` の版を上げた物が `develop` に入ったら、`release` のワークフローを `develop` で起動します。

```sh
gh workflow run release.yml --ref develop -f version=X.Y.Z -f dry_run=true    # 試し。公開しない
gh workflow run release.yml --ref develop -f version=X.Y.Z -f dry_run=false   # 公開まで
```

`dry_run` を書かなければ、試しになります。`notes` に Markdown を渡すと、release の説明の先頭に入ります。

| 段 | すること | 落ちたら |
| --- | --- | --- |
| build | 版・ブランチ・タグを確かめ、ビルドする。secrets は読めない | 何も残らない |
| sign | 別の Mac で、build の出力から決めた名前の物だけを取り出し、署名と公証をする。secrets はここだけ | 何も残らない |
| smoke | まっさらな別の Mac で zip を開いて起動し、落ちずに動いてふつうに終わるかを見る | 公開へ進まない。画面の写しとアプリの出力が、実行の記録（`smoke-records`）に残る |
| publish | 下書きを作って点検し、公開する。タグは公開と同時に付く。試しでは動かない | 公開の前に落ちたら、残っても下書きだけ。もう一度流すと、前の下書きを消して作り直す。公開したあとの確かめで落ちたら、release とタグが残り、同じ版では流し直しても止まる。版を上げて、次の版で出し直す |
| homebrew | `homebrew` のワークフローを起動し、終わるまで待つ（80 分まで）。公開した zip を照らし、書き換えた cask で入れて起動してから、tap に push する。試しでは動かない | 公開は残り、cask は前の版のまま。出た URL で実行を見て、直してから、下の「Homebrew の cask」で流し直す |

**人が見る段はありません。** 公開した release は、添付もタグも変えられません。まずい物を出したら、直して版を上げます。

**build の出力は信用しない決まりです。** 依存のコード（build script など）が動いた Mac から来るためです。`sign` は `scripts/unpack_build.py` の一覧にあるふつうのファイルだけを受け取り、写す・署名する・字を探す・比べる だけにします。動かしたり、台本や設定として読み込んだりする処理を `sign` に足さないでください。CEF の版を上げて中のファイルの名前が変わると、ここで止まるので、中身を見てから一覧を直します。CEF の `Info.plist` は `codesign` が読んで動きを変えるので、知っているキーと決めた実行ファイルの名前だけを、署名の前に通します（`package-macos.sh` の `check_framework_plist`）。

`release` と `homebrew` のワークフローが使う台本は、`.github/CODEOWNERS` にも並べます。並んでいるファイルを変えるプルリクエストには、持ち主の確認が要ります。台本を足したら、そこにも足してください。

要る物（リポジトリの設定）:

- immutable releases を有効にし、リポジトリの変数 `IMMUTABLE_RELEASES` を `enabled` にする（ワークフローからは設定を読めないので、有効にした人が知らせる。変数が無ければ公開の前に止まる）
- 環境 `release`。使えるブランチは `develop` だけにする
- 環境 `release` の secrets: `MACOS_SIGNING_P12_BASE64`・`MACOS_SIGNING_P12_PASSWORD`（証明書「Developer ID Application」を秘密鍵ごと書き出した p12 と、そのパスワード）、`APPLE_API_KEY_BASE64`（`.p8`）・`APPLE_API_KEY_ID`・`APPLE_API_ISSUER`
- 環境 `homebrew`。使えるブランチは `develop` だけにする
- 環境 `homebrew` の secret `HOMEBREW_TAP_APP_PRIVATE_KEY` と変数 `HOMEBREW_TAP_APP_CLIENT_ID`（tap の Contents に書き込める GitHub App）
- 使える action は、GitHub の公式（`actions/*`）と `Swatinem/rust-cache` だけにする。ワークフローにほかの action を足すときは、先にこの設定にも足す
- GitHub の非公開の脆弱性の報告を有効にする（[SECURITY.md](../SECURITY.md) が案内している窓口）

### Homebrew の cask

tap は [sny-tanaka/homebrew-tanacode](https://github.com/sny-tanaka/homebrew-tanacode) で、別のアプリの tanacode と同じ物です。`Casks/tanacode-ex.rb` を書き換えるのは `homebrew` のワークフローで、公開のあとに `release` が、手で流すときと同じ形で起動します。cask だけを流し直すときは、次のようにします。

```sh
gh workflow run homebrew.yml --ref develop -f version=X.Y.Z -f dry_run=true    # 試し。入れて起動するまで
gh workflow run homebrew.yml --ref develop -f version=X.Y.Z -f dry_run=false   # tap に push するまで
```

- tap に cask がまだ無ければ、`packaging/homebrew/tanacode-ex.rb` から作ります。2 回目からは、tap にある物の `version` と `sha256` の行だけを書き換えます。
- cask のほかの所を変えるときは、`packaging/homebrew/tanacode-ex.rb` と tap の両方を同じに直します。違っていると、ワークフローが知らせます。
- tanacode の cask には触りません。変わったファイルが `tanacode-ex.rb` 1 つでなければ止まります。

| 出た文 | 見る所 |
| --- | --- |
| 「公開は済んでいます。Homebrew の cask への反映だけが終わっていません」（`release`） | 続けて出る URL の、`homebrew` の実行。`release` は流し直さず、`homebrew` だけを流し直す |
| 「アプリの起こしたプロセスが…続いていたので、止めました」 | アプリが起動のときに始めた `brew` が長引いた。続く `brew uninstall` が落ちていたら、そのまま流し直す |
| 「push を断られました」 | 確かめている間に tap が進んだ（tanacode のリリースと重なったなど）。そのまま流し直す |
| 「入れて確かめた cask と、push する cask が違います」 | 確かめている間に tap の `tanacode-ex.rb` が変わった。流し直す |
| 「あとから変えられる release です」 | 出した release は変えられない形に直せない。immutable releases を有効にして、次の版で出し直す |
| 「cask は…より新しいです」 | 入れた版が古い。版を確かめる |
| 「tap の token を作る」で止まる | 環境 `homebrew` の secret と変数、GitHub App が tap に入っているか |
| `brew style`・`brew audit` で止まる | Homebrew の決まりが変わった。続けて出る指摘に合わせて、上の 2 つの cask を直す |

## 手元で作る

### 要る物

- ビルドに要る物（[使い方](guide.md#ソースから)にあります）
- Xcode（`notarytool` と `stapler`）と、ネットワーク
- キーチェーンに、証明書「Developer ID Application」
- App Store Connect の API キー（チームのキー。アクセスは Developer で足ります）を渡す環境変数

| 環境変数 | 中身 |
| --- | --- |
| `APPLE_API_KEY` | キーのファイル（`.p8`）の場所 |
| `APPLE_API_KEY_ID` | キー ID |
| `APPLE_API_ISSUER` | Issuer ID |

値はスクリプトの出力に出ません。ただし `notarytool` には引数で渡すしかないので、動いている間は、同じ Mac の `ps` でキーの場所と 2 つの ID が見えます（キーの中身は見えません）。

### 流す順

配る物は、最新の `develop` から作ります。`git status` に何も出ないことを確かめてください（コミットしていない変更があると、作る前に止まります）。

```sh
git switch develop && git pull --ff-only && git status --short
```

次の 3 つは `&&` でつないであり、どれかが失敗したら先へ進みません。

```sh
./scripts/package-macos.sh --release &&
  ./scripts/notarize-macos.sh --dry-run &&
  ./scripts/notarize-macos.sh
```

1. `package-macos.sh --release`: 前の回の `.app` と zip を消してから、署名した `.app` を作ります。Developer ID が無ければ止まります。cargo の設定ファイルや環境変数の `rustflags` は使いません。
2. `notarize-macos.sh --dry-run`: 送る手前までを確かめます。Apple には送りません。
3. `notarize-macos.sh`: 公証し、`target/release/tanacode-ex-<版>-mac-arm64.zip` を作ります。

最後に、配る zip の場所と SHA-256 が出ます。途中で失敗したら、この名前の zip は残りません（前に作った物も）。

## 失敗したとき

| 出た文 | 見る所 |
| --- | --- |
| 「公証に要る環境変数がありません」 | 続けて出る名前の環境変数を決める |
| 「コミットしていない変更があります」 | 続けて出るファイル。コミットするか、片付ける |
| 「作り終えた物ではありません」「今のコミットから作った物ではありません」 | `package-macos.sh --release` を流し直す（`make app` で作った物や、別のコミットの物は公証に出せない） |
| 「公証に出せる形ではないので、送りません」 | 上に出ている ✗ の行。部品の署名や許諾の文は `scripts/package-macos.sh` で入れる |
| 「ビルドした Mac のフォルダの名前が…残っています」 | `env!("CARGO_MANIFEST_DIR")` や `env!("OUT_DIR")` の値を、実行ファイルに残していないか。ファイルの場所の表示なら、`package-macos.sh` の置き換えが効いているか |
| 「公証が通りませんでした（状態: Invalid…）」 | 続けて出る Apple の記録の `issues`。`path` がどの部品か、`message` がわけ |
| 「公証が通りませんでした（状態: In Progress…）」か「不明」 | 待つ上限を過ぎたか、送れていない。受付の番号があれば、Apple の側では続いている。間を置いて、もう一度流す（送り直しても差し支えない） |
| 「アプリに公証の票を付けられませんでした」 | 通った直後は、票が取れないことがある。間を置いて、もう一度流す |
| 「Gatekeeper が通しません」 | 続けて出る `spctl` の文 |

署名の決まりは [architecture.md](architecture.md) の「`.app` の署名」にあります。
