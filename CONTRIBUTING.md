# tanacode-ex の開発

使い方と入れ方は[使い方](docs/guide.md)に、設計は [docs/architecture.md](docs/architecture.md) にあります。

## 貢献の流れ

- 不具合と要望は、まず [Issue](https://github.com/sny-tanaka/tanacode-ex/issues) へ書いてください。大きな変更は、作る前に Issue で相談してください。
- 脆弱性は Issue ではなく、[SECURITY.md](SECURITY.md) の手順で報告してください。
- PR は `develop` ブランチへ出してください。1 つの PR には 1 つの目的だけを入れます。
- 出す前に `make verify`（`make check` と `cargo test`）を通してください。GitHub Actions の macOS の CI は普段の PR では動かないので、結果を待たずにマージできます。
- CI が動くのはリリース PR（`Cargo.toml` の `version` を変える PR）だけです。リリース PR は CI が通ってからマージします。手順は[配る zip を作る](docs/release.md#リリース-pr)にあります。
- リリース前に macOS で確かめたいときは、`gh workflow run ci.yml --ref <ブランチ>` で CI を手動で動かせます。
- 画面を変えたときは、PR にスクリーンショットを付けてください。会話の中身・名前・パスなど、公開したくない物が写っていないかを確かめてください。

個人で作っているため、返事に時間がかかることや、方針に合わない PR を取り込まないことがあります。

送ってもらった変更は、このリポジトリと同じ [MIT ライセンス](LICENSE)で公開します。他社の製品のコードや、ライセンスの合わない素材を入れないでください。

## 始め方

必要なもの:

- Apple silicon の Mac と macOS 13 以降
- Rust 1.96 以降と Cargo
- cmake と ninja（`brew install cmake ninja`）
- Xcode Command Line Tools（`xcode-select --install`。`make app` には macOS 15 以降の SDK が必要です）

初めてのビルドでは、CEF（アプリに組み込む Chromium、約 200MB）をダウンロードします。

| コマンド | 内容 |
| --- | --- |
| `cargo run` | 起動します（内蔵ブラウザは動きません） |
| `make app` | `target/release/tanacode-ex.app` を作ります |
| `make try` | 作った `.app` を、毎回新しい空のデータのフォルダで開きます。いつものデータには触れません。同じ状態で続けるときは `make try TRY_DIR=…` |
| `make check` | 整形（`cargo fmt --check`）と、警告をエラーにした `cargo clippy --all-targets`、使わない日本語が無いか、同梱する許諾の文の一覧が今の依存と合っているかの確かめ |
| `make licenses` | 許諾の文の一覧を今の依存から作り直します。依存を変えたら流して、差分を一緒に入れてください |
| `cargo test` | テスト。API キーやログインは必要ありません |
| `make verify` | `make check` と `cargo test` を続けて実行します。PR の前の確認用です |

### ビルドを軽く保つ

- crate が 1 つなので、1 行の変更でも全体をコンパイルし直します。変更はまとめてから確かめ、`make verify` は最後に 1 回だけ実行してください。
- `cargo clippy` と `cargo test` はビルド結果を共有しません。途中の確認はどちらか片方で済ませてください。
- 開発用のビルドではデバッグ情報を減らしています。デバッガーで変数の値を見るときは `CARGO_PROFILE_DEV_DEBUG=full` を付けてください。
- `target` は変更のたびに大きくなります。大きくなりすぎたら `cargo clean` で削除できます。

`make app` の署名に使う証明書の決まりは、[使い方](docs/guide.md#ソースから)にあります。証明書が無いときの署名（ad-hoc）では、開くたびにキーチェーンの確認が出ることがあります。公証して配る zip を作る手順は、[配る zip を作る](docs/release.md)にあります。

ふだん使っているアプリと同じデータのフォルダでは、2 つ同時に動きません。新しいバージョンで開いたデータは、古いバージョンで開けないことがあるので、開発中の物は `make try` で開くと安全です。ただし、`make try` で登録した API キーは、ふだんと同じキーチェーンに入り、フォルダを捨てても残ります。不要になったら、アプリの中で接続を消してください。

## 書き方の決まり

- コメントと開発の文書は日本語で書きます。
- 日本語を書く前に[日本語の書き方](docs/japanese-style.md)を読んでください。使わない言葉の表があり、画面の文と文書に残っていると `make check` が止まります。Cargo を使わずに `python3 -I scripts/check_japanese.py` だけでも確かめられます。
- 画面の文言は日本語と英語の両方に対応し、`assets/locales/ja.json` と `assets/locales/en.json` に足します。
- README・`docs/guide`・`docs/privacy-and-safety` は、日本語と英語（`.en.md`）を同じ中身に直します。
- README は短い入口の頁です。くわしい説明は `docs/` に書きます。README の絵は `cargo test readme_pictures -- --ignored` で撮り直せます（データは架空の物）。
- 会社ごとの違いは、`src/provider.rs` とその下のアダプターに閉じ込めます。会話の出来事・ツールの登録・権限・親子のエージェントは、共通の Runtime が受け持ちます。
- 画面の部品と色は、[docs/architecture.md](docs/architecture.md) の「画面の決まりごと」にそろえます。
- 警告は残しません。どうしても残すときは、その場所に理由を添えた `#[allow(...)]` で抑えます。
- 権限の判定を変えるときは、通してはいけない例のテストも足します。

AI のエージェントに作業を頼むときの決まりは [AGENTS.md](AGENTS.md) にあります。
