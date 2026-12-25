.PHONY: app check check-signing clean licenses try verify

app:
	./scripts/package-macos.sh

# make app で作った .app の、全部の部品の署名・Hardened Runtime・entitlements・Team ID・macOS の下限を確かめる（起動しない）。
check-signing:
	./scripts/check-macos-signing.sh

# 前の設定やデータを使わずに、毎回空のフォルダをデータ領域にして .app を開く（今のデータには触れない）。
# 同じフォルダで続けるときは make try TRY_DIR=…（開いたときに表示するフォルダ）。
try:
	./scripts/try-fresh.sh

# 警告が 1 つでもあれば止める（cargo build と cargo clippy の両方。テストのコードも見る）。
# 依存と、同梱する許諾の文の一覧がずれていても、macOS の sh で落ちる書き方がスクリプトにあっても止める。
# 画面の文と文書に、docs/japanese-style.md の表の使わない言葉があるときも止める。
check:
	python3 -I scripts/check_shell.py
	python3 -I scripts/check_japanese.py
	cargo fmt --check
	cargo clippy --all-targets -- -D warnings
	python3 -I scripts/crate_licenses.py --check

# PR の前の確認をまとめて実行する。変更のたびではなく、まとめて 1 回だけ使う。短く終わる check が先なので、
# 警告などがあれば、重いテストのビルドを始める前に止まる。
verify: check
	cargo test

# 同梱する Rust の crate の許諾の文の一覧（assets/licenses/rust-crates.txt）を、今の依存から作り直す。
licenses:
	python3 -I scripts/crate_licenses.py

clean:
	cargo clean
	rm -rf target/release/tanacode-ex.app
