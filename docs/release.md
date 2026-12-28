# 配る zip を作る

配るのは Apple silicon 用の zip だけです。バージョンは `Cargo.toml` の `version` で決まります。

ふだんは、自分の Mac で 1 つのコマンドを実行してビルドから公開まで進めます（下の「公開」）。ワークフローが動かないときは、下の「手元で作る」で同じ物を作れます。

## 公開する

### リリース PR

macOS の CI（`make check` と `cargo test`）は、リリースの前にだけ動きます。普段の PR では動きません。

1. 入れたい変更をすべて `develop` にマージしてから、`Cargo.toml` と `Cargo.lock` のバージョンを上げる PR を `develop` へ出します。これがリリース PR です。
2. CI が動きます。`Cargo.toml` の `version` が変わる PR かどうかで見分けるので、ブランチの名前や題名は自由です。
3. 自分の Mac で `check` を動かします（下の「自分の Mac で CI を動かす」）。24 時間つながなければ失敗になります。
4. `check` が**成功**になったらマージします。「スキップ」はテストしていないという意味です。リリース PR でスキップになっていたら、`version` が変わっているかを確かめてください。

失敗したときは、直しを別の PR で `develop` に入れてからリリース PR に取り込むか、リリース PR に直接入れます。どちらでも CI がもう一度動きます。

GitHub の macOS のランナーでも動かせます。空きが見つからないと 15〜20 分ほどで始まらないまま終わりますが、自動でやり直します（下の「空きが無いときの自動のやり直し」）。

```sh
gh workflow run ci.yml --ref <リリース PR のブランチ>
```

リリース PR をマージしてから公開するまでの間に別の PR を入れたら、その変更は CI を通っていません。公開の前に `develop` で CI を手動で動かし、成功を確かめてください。

```sh
gh workflow run ci.yml --ref develop
```

普段の PR と `develop` への push では動かないので、macOS だけで起きる不具合はリリース PR でまとめて見つかります。GitHub のランナーのキャッシュは 7 日使わないと消えます。無いときは 25〜35 分ほどかかる見込みです。

### 空きが無いときの自動のやり直し

GitHub の macOS のランナーを確保できずに終わった `ci` と `release` は、`rerun` のワークフロー（`.github/workflows/rerun.yml`）がやり直します。起動し直す必要はありません。

- **やり直すもの**: 手動で起動した実行のうち、ランナーを確保できず手順が 1 つも動かなかったもの。成功したジョブはそのまま残るので、`release` の sign だけが始まらなかったときはビルドからやり直しません。
- **やり直さないもの**: テストやビルドの失敗、自分で中止した実行、自分の Mac を待つ実行、publish が一度でも始まった `release`、同じブランチで後から同じワークフローを起動したときの古い実行。
- **上限**: 最初の起動を含めて 13 回です。空きが無いままなら 3〜4 時間ほどで終わり、`rerun` が失敗になります。時間を置いて新しく起動すると、1 回目から数え直します。
- **やめるとき**: 待っている `ci` か `release` の実行を中止します。`rerun` だけを中止したときは、待っている実行が残ります。

やり直すまでの短い間、元の実行は「失敗」と表示されます。`release` を `dry_run=false` で起動したときは、空きが見つかった時点でそのまま公開まで進みます。

`rerun` は `develop` にあるファイルで動くので、変更は `develop` にマージしてから有効になります。見分けるのに GitHub が残す文を使っています。文が変わるとやり直さなくなるので、`rerun` の実行に出る理由を見て `NOT_ACQUIRED` を直してください。

### 自分の Mac で CI を動かす

普段のユーザーのターミナルで実行します。画面を切り替える必要はありません。最初に 1 回だけ、CI 専用のユーザー `tanacodeci`（管理者権限なし）を作成し、そのユーザーに Rust をインストールします。

```sh
./scripts/ci-on-own-mac.sh setup
```

リリース PR ごとに、PR の番号を付けて実行します。登録用のトークンは `gh` で自動で取得します。1 つのジョブが終わると登録が外れ、残ったプロセスと作業用のファイルも削除されます。

```sh
./scripts/ci-on-own-mac.sh run <PR の番号>
```

依存ライブラリのビルド結果（CEF を含む）は、CI 専用のユーザーのフォルダに最新の 1 つだけ残し、次の実行で使います。

- **残すとき**: `check` が成功したときと、失敗と確定したとき。失敗でも残すのは、直したあとに最初からビルドし直さないためです。途中で止めた回と時間切れの回の結果は残さず、その前の結果をそのまま使います。
- **残さないもの**: tanacode-ex 自身のビルド結果。毎回コンパイルとテストをやり直すので、前回の結果で合格にはなりません。
- **最初からビルドし直すとき**: Rust・clang・macOS の SDK・CMake のどれかが変わったときと、使わなくなった物が増えて最初の 1.5 倍を超えたとき。依存ライブラリだけが変わったときは、変わったものだけをビルドします。

結果を疑うときや、ディスクを空けたいときは削除します。

```sh
./scripts/ci-on-own-mac.sh clear-cache
```

公開用のビルド（下の「公開」と「手元で作る」）では、このビルド結果を使いません。

やめるときは `./scripts/ci-on-own-mac.sh remove` で、CI 専用のユーザーをビルド結果ごと削除します。

GitHub は、公開リポジトリでのセルフホストランナーをすすめていません（[Secure use reference](https://docs.github.com/en/actions/reference/security/secure-use)）。フォークの PR はワークフローを書き換えられ、つないでいる Mac でコードを実行できるためです。次の設定とスクリプトの両方で防ぎます。

- リポジトリの設定で、PR を作成できる人を Collaborators only にし、外部の人の PR は毎回承認するまでワークフローを動かさない。この設定を緩めたら、この方法は使わない。
- つなぐのは、確認した 1 つのジョブの間だけにする。別のコミットのジョブが届いたら、最初の手順の前にランナーごと停止する。
- ジョブは CI 専用のユーザーで動かし、`gh` のログイン・SSH の鍵・キーチェーンを渡さない。

残る危険もあります。

- リリース PR と依存ライブラリのコードは、サンドボックスなしで実行されます。CI 専用のユーザーから読めるファイルと、`localhost` で動いているサービスには届きます。
- 公開されるログの「Set up job」に Mac の名前が 1 回出ます。ランナーが固定で書き出すため、伏せられません。

### 公開

リリース PR が `develop` に入ったら、普段のユーザーのターミナルで実行します。最初に 1 回だけ、管理者権限のない専用のユーザーを 2 つ作成します。

```sh
./scripts/release-on-own-mac.sh setup
```

公開は次のコマンドです。変更点は Markdown のファイルで渡し、リリースの説明の先頭に入ります。空にするときは `/dev/null` を渡します。

```sh
./scripts/release-on-own-mac.sh dry-run                 # 試し。署名と公証まで行い、公開しない
./scripts/release-on-own-mac.sh publish <変更点.md>       # 公開と Homebrew への反映まで
```

どちらも `develop` の最新のコミットから作ります。ローカルのファイルは使いません。最初に sudo のパスワードを聞き、その後は何も聞かずに最後まで進みます。試しは、公開済みのバージョンのままでも動かせます。

スクリプトは `release` のワークフローを起動し、そのうち macOS が必要なジョブだけをこの Mac で受け取ります。

| ジョブ | 動く場所 | すること | 失敗したとき |
| --- | --- | --- | --- |
| build | この Mac（`tanacodebuild`） | バージョン・ブランチ・タグを確かめ、ソースと依存ライブラリをダウンロードして、キャッシュを使わずにビルドする | 公開へ進まない。リリースもタグも残らない |
| sign | この Mac（`tanacodesign`） | build の出力を受け取り、証明書とキーを一時的に置いて署名と公証をし、削除する | 同上 |
| publish | GitHub の Linux | 下書きを作って点検し、公開する。タグは公開と同時に付く。試しでは動かない | 公開の前なら、残っても下書きだけ。やり直すと、前の下書きを削除して作り直す。公開の後の確認で失敗したら、リリースとタグが残る。バージョンを上げて出し直す |
| homebrew | GitHub の Linux | `homebrew` のワークフローを起動し、終わるまで待つ（20 分まで）。公開した zip を照合し、cask のバージョンと SHA-256 を書き換えて tap に push する。試しでは動かない | 公開は残り、cask は以前のバージョンのまま。下の「Homebrew の cask」でやり直す |

**Mac の電源**: sign が終わるまで切らないでください。その間は自動ではスリープしません。終わると「この Mac での作業は終わりました」と表示され、残りは GitHub だけで進みます。

**中止**: 署名が終わるまでは Ctrl+C で中止でき、公開へは進みません。

**やり直し**: 成功したジョブはそのままにして、続きから再開できます。build が成功していれば、ビルドはやり直しません。build の出力が残る 3 日の間に実行してください。

```sh
./scripts/release-on-own-mac.sh resume <実行の ID>
```

再開しても、使うコミットは最初に起動したときのままです。コードを直したときは、`dry-run` か `publish` を最初から実行してください。

**片付け**: 専用のユーザーのプロセスとファイルは、始める前とジョブが終わるたびに削除します。失敗や Ctrl+C での中止でも削除します。途中で電源が切れたときは削除できないので、起動した後に `./scripts/release-on-own-mac.sh clean` を実行してください。やめるときは `remove` で、ユーザーごと削除します。

macOS がコンテナの管理用に作るファイル（`Library/Containers` などの中の `.com.apple.containermanagerd.metadata.plist`）と空のフォルダは、root でも削除できないことがあるので残します。鍵とビルド結果は書かれない場所です。連絡先の設定ファイル（`Library/Preferences/com.apple.AddressBook.plist`）も削除できないことがあるので、通常のファイルなら残します。原因は macOS のプライバシー保護と推測しています。sign は build のホームを読まず、sign のホームには build から書けないので、残ったファイルが build から sign へ渡ることはありません。残したファイルがあるときは、そのパスを表示します。ほかのファイルを削除できないときは、次の実行を始めません。署名の後の片付けで失敗したときは、公開の結果まで見届けてから、残ったファイルを表示して失敗で終わります。

**人が見る段も、アプリが起動するかの確かめもありません。** 自動で見るのは、署名・公証の票・Gatekeeper の判定までです。起動しない物を作っても、公開まで進みます。公開したリリースは、添付もタグも変えられません。問題のある物を出したら、直してバージョンを上げます。先に自分で開いてみたいときは、試しで作った zip を取得できます（3 日残ります。コマンドは試しの最後に表示されます）。

#### 署名の鍵を守る仕組み

署名の鍵は GitHub の環境 `release` に登録したままにし、sign のジョブにだけ届きます。Mac に保存しておく必要はありません。

- **ビルドと署名を分ける**: 依存ライブラリのコード（build script など）は `tanacodebuild` だけで動かします。鍵が届くのは、そのプロセスをすべて停止し、ファイルを削除した後の `tanacodesign` だけです。
- **ビルドの出力を信用しない**: sign は、`scripts/unpack_build.py` の一覧にある普通のファイルだけを取り出し、コピー・署名・文字の検索・比較だけに使います。実行したり、スクリプトや設定として読み込んだりする処理を追加しないでください。CEF のバージョンを上げて中のファイルの名前が変わると、ここで止まるので、中身を見てから一覧を直します。
- **CEF の `Info.plist` を先に確かめる**: `codesign` が読んで動きを変えるので、知っているキーと決めた実行ファイルの名前だけを、署名の前に通します（`package-macos.sh` の `check_framework_plist`）。
- **ほかのジョブを受け取らない**: ランナーは 1 つのジョブが終わると登録が外れます。待ち合わせのラベルは毎回変わり、起動した実行のジョブでなければ、最初の手順の前にランナーごと停止します。PR を作成できる人が Collaborators only でなければ、始めません。フォークの PR には、環境 `release` の secrets も渡りません。

残る危険もあります。

- 悪い依存ライブラリは、配る物の中身そのものを変えられます。別のユーザーに分けても防げないので、依存を上げるときは中身を見てください。macOS の権限の境界を破る物があれば、鍵にも届きます。
- 署名の間は、証明書を入れたキーチェーンと公証のキーのファイルが `tanacodesign` のフォルダにあります。この Mac の管理者（普段のユーザーも sudo で）からは読めます。
- `security` と `notarytool` には引数で渡すしかない値があります。動いている間は、同じ Mac の `ps` で、p12 のパスワード・キー ID・Issuer ID が見えます。証明書と公証のキーの中身は見えません。
- 公開されるログに、Mac の名前がジョブごとに 1 回出ます。

#### GitHub の Mac で動かす

自分の Mac を使えないときは、ワークフローを直接起動します。build と sign がそれぞれ GitHub の macOS のランナーの空きを待ちます。空きが無くて始まらなかったときは、上限まで自動でやり直します（上の「空きが無いときの自動のやり直し」）。

```sh
gh workflow run release.yml --ref develop -f version=X.Y.Z -f dry_run=true    # 試し。公開しない
gh workflow run release.yml --ref develop -f version=X.Y.Z -f dry_run=false   # 公開まで
```

`dry_run` を書かなければ、試しになります。`notes` に Markdown を渡すと、リリースの説明の先頭に入ります。

#### リポジトリの設定

`release` と `homebrew` のワークフローが使うスクリプトは、`.github/CODEOWNERS` にも並べます。並んでいるファイルを変えるプルリクエストには、持ち主の確認が必要です。スクリプトを追加したら、そこにも追加してください。

必要なもの（リポジトリの設定）:

- immutable releases を有効にし、リポジトリの変数 `IMMUTABLE_RELEASES` を `enabled` にする（ワークフローからは設定を読めないので、有効にした人が知らせる。変数が無ければ公開の前に止まる）
- 環境 `release`。使えるブランチは `develop` だけにする
- 環境 `release` の secrets: `MACOS_SIGNING_P12_BASE64`・`MACOS_SIGNING_P12_PASSWORD`（証明書「Developer ID Application」を秘密鍵ごと書き出した p12 と、そのパスワード）、`APPLE_API_KEY_BASE64`（`.p8`）・`APPLE_API_KEY_ID`・`APPLE_API_ISSUER`
- 環境 `homebrew`。使えるブランチは `develop` だけにする
- 環境 `homebrew` の secret `HOMEBREW_TAP_APP_PRIVATE_KEY` と変数 `HOMEBREW_TAP_APP_CLIENT_ID`（tap の Contents に書き込める GitHub App）
- 使える action は、GitHub の公式（`actions/*`）と `Swatinem/rust-cache` だけにする。ワークフローにほかの action を足すときは、先にこの設定にも足す
- GitHub の非公開の脆弱性の報告を有効にする（[SECURITY.md](../SECURITY.md) が案内している窓口）

### Homebrew の cask

tap は [sny-tanaka/homebrew-tanacode](https://github.com/sny-tanaka/homebrew-tanacode) で、別のアプリの tanacode と同じ物です。`Casks/tanacode-ex.rb` を書き換えるのは `homebrew` のワークフローで、公開のあとに `release` が、手動で動かすときと同じ形で起動します。cask だけを流し直すときは、次のようにします。

```sh
gh workflow run homebrew.yml --ref develop -f version=X.Y.Z -f dry_run=true    # 試し。照らして書き換えるまで
gh workflow run homebrew.yml --ref develop -f version=X.Y.Z -f dry_run=false   # tap に push するまで
```

- tap に cask がまだ無ければ、`packaging/homebrew/tanacode-ex.rb` から作ります。2 回目からは、tap にある物の `version` と `sha256` の行だけを書き換えます。
- cask のほかの所を変えるときは、`packaging/homebrew/tanacode-ex.rb` と tap の両方を同じに直します。違っていると、ワークフローが知らせます。
- cask で入れて起動する確かめと、`brew style`・`brew audit` はしません。Homebrew の決まりが変わって入れられなくなっても、ここでは止まりません。
- tanacode の cask には触りません。変わったファイルが `tanacode-ex.rb` 1 つでなければ止まります。

| 出た文 | 見る所 |
| --- | --- |
| 「公開は済んでいます。Homebrew の cask への反映だけが終わっていません」（`release`） | 続けて出る URL の、`homebrew` の実行。`release` は流し直さず、`homebrew` だけを流し直す |
| 「push を断られました」 | 書き換えている間に tap が進んだ（tanacode のリリースと重なったなど）。そのまま流し直す |
| 「あとから変えられる release です」 | 出した release は変えられない形に直せない。immutable releases を有効にして、次のバージョンで出し直す |
| 「cask は…より新しいです」 | 入れたバージョンが古い。バージョンを確かめる |
| 「tap の token を作る」で止まる | 環境 `homebrew` の secret と変数、GitHub App が tap に入っているか |

## 手元で作る

### 必要なもの

- ビルドに必要なもの（[使い方](guide.md#ソースから)にあります）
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
3. `notarize-macos.sh`: 公証し、`target/release/tanacode-ex-<バージョン>-mac-arm64.zip` を作ります。

最後に、配る zip の場所と SHA-256 が出ます。途中で失敗したら、この名前の zip は残りません（前に作った物も）。

## 失敗したとき

| 出た文 | 見る所 |
| --- | --- |
| 「公証に必要な環境変数がありません」 | 続けて出る名前の環境変数を決める |
| 「コミットしていない変更があります」 | 続けて出るファイル。コミットするか、片付ける |
| 「作り終えた物ではありません」「今のコミットから作った物ではありません」 | `package-macos.sh --release` を流し直す（`make app` で作った物や、別のコミットの物は公証に出せない） |
| 「公証に出せる形ではないので、送りません」 | 上に出ている ✗ の行。部品の署名や許諾の文は `scripts/package-macos.sh` で入れる |
| 「ビルドした Mac のフォルダの名前が…残っています」 | `env!("CARGO_MANIFEST_DIR")` や `env!("OUT_DIR")` の値を、実行ファイルに残していないか。ファイルの場所の表示なら、`package-macos.sh` の置き換えが効いているか |
| 「公証が通りませんでした（状態: Invalid…）」 | 続けて出る Apple の記録の `issues`。`path` がどの部品か、`message` がわけ |
| 「公証が通りませんでした（状態: In Progress…）」か「不明」 | 待つ上限を過ぎたか、送れていない。受付の番号があれば、Apple の側では続いている。間を置いて、もう一度流す（送り直しても差し支えない） |
| 「アプリに公証の票を付けられませんでした」 | 通った直後は、票が取れないことがある。間を置いて、もう一度流す |
| 「Gatekeeper が通しません」 | 続けて出る `spctl` の文 |

署名の決まりは [architecture.md](architecture.md) の「`.app` の署名」にあります。
