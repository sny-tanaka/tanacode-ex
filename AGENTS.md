tanacode-ex は、macOS で動く Rust のデスクトップアプリです。

アプリの説明、画面の日本語文言、コメント、開発文書は日本語で書きます。画面は日本語・英語の両方に対応し、文言は `assets/locales/ja.json` と `assets/locales/en.json` に追加します。README を変更したら README.en.md も同じ内容に更新します。

Provider ごとの違いは `src/provider.rs` のアダプターに閉じ込め、会話イベント、ツール登録、権限、親子エージェントの管理は共通 Runtime が担います。外部 CLI や SDK の内部仕様に共通 Runtime を依存させません。

画面は tanacode（同じ作者の別のアプリ。<https://github.com/sny-tanaka/tanacode>）の思想にそろえます。選ばせる部品は文字だけにせずアイコンで意味を表し、伝わりにくいときだけアイコンと文字を並べます。選択状態は紫にします。くわしくは `docs/architecture.md` の「画面の決まりごと」にあります。

PR の前に `make check` と `cargo test` を通します。画面変更時はアプリを起動せず、可能な範囲でビルドと静的確認を行います。

macOS の CI は、`Cargo.toml` の `version` を変えるリリース PR だけで動きます。普段の PR では CI を待たず、リリース PR では CI が通ってからマージします。途中で確かめたいときは `gh workflow run ci.yml --ref <ブランチ>` で動かします。

PR を出す前に `make check`（`cargo fmt --check` と、警告をエラーにした `cargo clippy --all-targets`）を通し、警告を残さないでください。どうしても残す警告は、crate 全体ではなく、その場所に理由を添えた `#[allow(...)]` で抑えます。

`make check` は、同梱する許諾の文の一覧が今の依存と合っているかも確かめます。依存を変えたら `make licenses` で作り直し、差分を確かめて一緒に入れてください。
