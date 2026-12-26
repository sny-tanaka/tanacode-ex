# データと処理を画面から切り離す設計

この文書は提案です。ユーザーの確認が済むまで実装しません。行番号は `af40084`（2026-12-26 の develop。描かずに進める処理を分けた PR #80 を含む）の物です。**確認済み**はコードで確かめたこと、**推測**はまだ確かめていないことを指します。

## 要約

- **問題**: スマホの API が返す一覧と会話は、Mac の画面のオブジェクト `TanacodeApp` が作ります。スマホからの操作も、画面のスレッドが受け取るまで進みません。
- **おすすめの形**: 状態と処理を `Core` にまとめ、専用のスレッド 1 本だけが持ちます。Mac の画面とスマホの API は同じ立場になり、操作をメッセージで送り、公開された読み取り専用の状態を読みます。スマホの API は既にこの形（`Command` と `Snapshot`）なので、相手を画面からコアに替えるだけで済みます。
- **順番の変更**: 「チャンネル → エージェント → 予約」の順に別のスレッドへ移す方法は勧めません。投稿がエージェントを起動し、エージェントが投稿するため、片方だけを移すと互いに待ち合います。先に同じスレッドの中で `Core` へ集め、画面の読み書きを置き換え、最後に 1 回だけスレッドを分けます。
- **段階**: 段階 0〜7 で、PR は 15〜20 件の見込みです。どの段階で止めてもアプリは動きます。
- **注意**: スマホが画面を完全に待たなくなるのは段階 6 です。ウィンドウが隠れている間の停止は PR #80 で直しました。段階 6 までに増える効果は、段階 0 の小さな改善だけです。
- **決めてもらうこと**: 効果が段階 6 まで出ない進め方でよいか、Mac の画面の表示がわずかに遅れることを許すか、移行中の大きな機能追加をどう扱うか（[6 章](#6-リスクと決めてもらうこと)）。

## 1. 今の状態

### スマホが画面を待つ所（確認済み）

1. スマホの操作は `Command` として送られ（`src/remote_server.rs:2564`）、画面の `sync_remote_app` が受け取る（`src/app.rs:26929`）。
2. 一覧と会話は、同じ関数が `remote_snapshot` で作って公開する（`src/app.rs:26989`）。スマホが開いた場所だけを作るため、初めて開く場所は必ず画面の処理を待つ（`src/app.rs:27254`、`src/remote_app.rs` の `waits_for`）。
3. この関数を呼ぶのは `handle_events`（`src/app.rs:16441`）で、`handle_events` を呼ぶのは `advance`（`src/app.rs:32757`）だけ。

PR #80 で、フレームの処理は描かずに進める `advance`・`tick`（`src/app.rs:32740`、`32824`）と、描くだけの `show`（`src/app.rs:32860`）に分かれました。eframe は `advance` を `logic` から呼ぶので、ウィンドウが隠れていても進みます。ただし、どちらも画面のスレッドで順に動きます。次の場合は今もスマホが待ちます。

- 描画に時間がかかっている間
- ファイルやフォルダを選ぶダイアログを Mac で開いている間。`rfd::FileDialog` を画面のスレッドで同期的に呼ぶ所が 13 か所ある（`src/app.rs:4468`、`src/attach.rs:968`、`src/composer.rs:407` など）。呼び出しが返るまで次のフレームが来ないことは推測で、実機では未確認

### フィールドの分類

`TanacodeApp`（`src/app.rs:2942`）の 285 個を分けました。全部の名前は[付録](#付録-フィールドの一覧)にあります。

| 分類 | 数 | 主な物 |
| --- | --- | --- |
| コアに移す | 104 | チャンネルと投稿、設定、DB、接続とモデル、受け箱と配達、worktree、アーカイブ、予約、スマホの待ち受け、アップデート |
| 画面に残す | 138 | 表示中の場所、ダイアログ、入力中の文字、スクロール、行の高さ、テクスチャ、エディタ、エクスプローラー、検索 |
| 分割が必要 | 36 | 下の表 |
| テスト専用 | 7 | `os_notices`、`screenshot_page` など |

| 分割が必要な物 | コア | 画面 |
| --- | --- | --- |
| `agents`（`Agent` は `src/app.rs:1089`） | 会話の行、履歴、作業中か、確認と質問、受け箱、CLI、MCP | 入力中の文字、スクロール、開いたツール、開いたメニュー、質問への答えかけ、拒否する理由 |
| `active` | 会話を保持する相手の集まり（下の「閲覧の状態」） | 選択中の相手 |
| `toasts`、`last_error`、`notices`、`attention` | 何を知らせるか、取り消しの期限と確定、失敗の戻り値 | 表示、ホバー中の延長 |
| `l`、`ctx`、`clock` | 文言と、画面の時刻に頼らない時計 | 文言、描画、再描画の依頼 |
| `window_focused`、`read_bottom` | 画面から届いた「閲覧の状態」 | 実際のフォーカスとスクロール |
| 投稿の範囲の読み込み（`window` など 10 個） | どこまで読み込むか、要約 | 見えている位置、広げる依頼 |
| 書きかけと添付（`drafts` など 8 個） | 保存と、画像ファイルの管理 | 編集中の内容 |
| `translations`、`phone_diagrams`、`post_files`、`plugin_panel`、`importing` など | 結果とジョブ | テクスチャ、ダイアログ |

### 処理の分類

`impl TanacodeApp` の関数を、引数に `Ui` か `egui::Context` があるかで機械的に分けました（テストを除く。目安）。

| 分類 | 関数 | 行 | 行き先 |
| --- | --- | --- | --- |
| 描く関数 | 170 | 約 11,600 | 画面。描かない `advance`・`tick` などの数個は分割する |
| それ以外 | 821 | 約 19,700 | 大半はコア。画面の移動、入力欄、スクロールの関数は画面に残す |

描く関数は、状態を変える別の関数 142 種類を延べ 209 か所で直接呼んでいます。これが画面側の置き換えの量です。

### 絡んでいて難しい所（確認済み）

| 所 | 何が絡んでいるか | 分け方 |
| --- | --- | --- |
| `advance` と `tick` | 出来事や予約と一緒に、エディタの図、タブ、エクスプローラーのフォルダも進める（`32763`、`32769`、`32837`） | コアの `step` と、画面だけの更新に分ける |
| 投稿と配達 | `publish_with_images` が相手の会話を読み、`deliver` で作業を始める（`src/app.rs:12693`、`12834`、`12841`）。逆に、エージェントの出来事が投稿する（`16500`） | チャンネルとエージェントを同じスレッドに置く |
| 既読と通知 | 前のフレームで一番下まで描いたかで既読を進め（`13274`）、フォーカスと表示中の場所で通知を決める（`13260`、`13376`） | 画面が「閲覧の状態」を送り、コアが判定する |
| 会話のメモリ解放 | 選択中、表示中、書き出し中の会話を残す（`9132`） | 画面も、スマホと同じく「開いている会話」を申告する |
| 送信 | `send` が入力欄、添付、引用を直接読み、失敗したら残す（`14944`）。MCP の接続を待った後は、出来事の処理が入力欄を見て送り直す（`16078`） | 送る内容を 1 つのコマンドにまとめ、結果が届くまで入力欄に残す。送り直しは画面が行う |
| 取り消し | スタンプの削除は、トーストが消えた時に確定する（`6912`）。トーストを進めるのは `show` だけなので、隠れている間は確定しない（`32866`）。ホバー中は期限が延びる（`src/toast.rs:671`） | 期限と確定をコアへ移す。延長は画面から依頼する |
| 失敗の返し方 | `last_error` をエージェントへの返事に使う（`6122`、`src/phone_me.rs:97`） | 先に `Result` を返す形へ直す |
| 終了 | 未保存のファイル（画面）、作業中のエージェントと worktree の片付け（コア）を 1 つの関数で判定する（`23951`） | 3 章の終了の手順 |
| 位置での指定 | `View::Agent(index)` のように、表示中の相手を配列の位置で持つ（`16422`） | 境界を越える物は ID にする。コアの中は位置のままでよい |
| 確認への回答 | スマホは確認の ID を照合する（`src/phone_asks.rs`）が、Mac のボタンは表示中の確認にそのまま答える（`33521`、`1825`） | Mac からの回答にも ID を付ける |
| スマホの図と翻訳 | 図は `egui::Context` でテクスチャを作る（`src/diagram.rs:251`）。翻訳も `Context` を受け取る（`src/translate.rs:627`） | 画像の生成とテクスチャ化を分け、再描画の依頼は `wake` に替える |

一方で、既に分かれている物もあります（確認済み）。Runtime は `wake` を通して画面を起こすため egui を知りません（`src/wake.rs`）。ターミナルと内蔵ブラウザは、画面と API サーバーが同じ物を共有しています（`src/remote_app.rs:2013`）。`db`、`store`、`channel`、`scheduled`、`memo` は egui を使っていません。

## 2. 目標の形

```text
Mac の画面（メインスレッド） ─┐ Command        ┌─ Agent Runtime（tokio）
                             ├──────→ Core ←──┤   UiEvent
スマホの API（tokio） ────────┘  専用スレッド    └─ 予約の時刻、ほかのスレッドの結果
        ↑                           │
        └──── 公開された状態（Arc） ←─┘
             画面だけへの依頼（Effect）→ Mac の画面
```

### 候補の比較

| 観点 | A. 専用スレッドとメッセージ | B. `Arc<Mutex<Core>>` | C. 種類ごとの共有状態とロック |
| --- | --- | --- | --- |
| スマホの待ち時間 | 描画を待たない | 描画がロックを持つ間は待つ。ファイル選択のダイアログはロックの外へ出す必要がある | 短い |
| 画面の描画速度 | 処理中も描ける。公開用の状態を作る費用が増える | コアの処理中（会話の読み込みなど）は描画が止まる。今と同じ程度 | 描画中に多くのロックを取る |
| 順番の保証 | 1 つのキューで決まる | ロックを取れた順。操作の順番は別に管理する | 種類をまたぐ操作（投稿と配達）の順番を保証しにくい |
| デッドロック | コアが画面の返事を待たない決まりだけで防げる | 二重のロックと、`MemoStore` など内側のロックとの順番に注意が必要 | 最も起きやすい |
| 実装の量 | 最も多い。画面の読み書き（延べ 209 か所と、読むだけの所）を置き換える | 最も少ない | 多い。操作ごとの設計も必要 |
| 途中で止めた場合 | 段階 5 まではスレッドが増えず安全 | 動くが、画面を待つ問題が形を変えて残る | 持ち主が分かりにくくなる |

**A をおすすめします。** ユーザーの指摘は「スマホの API に画面が関係するのはおかしい」で、B では描画との待ち合いが残ります。A はスマホの API で既に動いている形で、`Command` の返事、送信の重複防止、ID の照合、差分の送信をそのまま使えます。実装の量は多くなりますが、画面の置き換えを同じスレッドの中で少しずつ進められます。

B は、段階 4 の後に一時的に使えば、スマホへの効果を早く出せます。ただしロックの確認作業が後で不要になり、一時的な危険も増えるため、おすすめには含めません。

### A の決まり

- **持ち主**: `Core` は専用スレッドだけが持つ。`src/core/` に置き、`egui` と `eframe` を使わない。本体の DB の接続（`db`）もコアだけが使う。独自の接続を持つ `MemoStore` と `Scheduled`、アーカイブを消すスレッド（`src/app.rs:8543`）、読むだけの接続は今のままにする。
- **受け取り**: コアは「次の期限まで待つ」ループで動く。`request_repaint_after` で頼んでいた時刻を、コアの期限の一覧に置き換える。出来事が届いたら `wake` で起こす。
- **操作**: `Command` に送り元（Mac かスマホ）と返事の送り先を付ける。Mac とスマホで同じ操作は、同じ関数を通す。
- **読み取り**: コアは変更をまとめて `Arc` で公開する。会話の行と投稿は 1 件ずつ `Arc` にし、変わった物だけを作り直す。画面は 1 フレームの間、同じ公開状態を使う。
- **変更の通知**: 公開した時に番号を進め、画面には `request_repaint`、スマホには `watch` で知らせる。通知には内容を入れず、受け手が最新の公開状態を読む。
- **閲覧の状態**: 画面は、フォーカス、開いているチャンネル・スレッド・会話、一番下まで見えているかを送る。
- **画面だけへの依頼**: `Effect` は、トースト、ブラウザで URL を開く、ウィンドウを前に出す、エディタとエクスプローラーの読み直し、終了に限る。失われると困る状態は `Effect` ではなく公開状態に入れる。
- **待ち方**: コアは画面の返事を待たない。画面もフレームの中でコアの返事を待たない。例外は終了時だけで、上限を付ける。
- **重い処理**: git やファイルのコピーは、今と同じくほかのスレッドで行う。コアの中の会話の読み込みは同期のままとし、遅い場合は計測してから分ける。

## 3. 守ること

- **今の動作**: 画面の見た目、キー操作、文言は変えない。変わりうるのは、操作の結果が次以降のフレームで出ることだけ。送信と入力欄の消去は、返事が届くまで「送信中」として扱い、二重に送らない。
- **保存データ**: DB の表、設定、下書き、ファイルの場所は変えない。移行の処理を追加せず、どの段階のバージョンにも戻せるようにする。
- **権限の確認**: `PermissionEngine` と Runtime の判定は変えない。回答には確認の ID を必須にし、今の確認と違えば捨てる。スレッドを分けると、ボタンを押した時に次の確認へ替わっている場合があるため。人が入力した部分とそうでない部分の区別（`src/judge.rs` の `UserText`）も、コマンドで欠かさず運ぶ。
- **操作の順番**: Mac とスマホの操作は 1 つのキューに入れ、届いた順に処理する。1 人のエージェントの出来事の順番も保つ。`handle_events` の中の順番（引き取り待ちの依頼 → 回答の配達 → 受け箱 → 出来事 → スマホ。`src/app.rs:16337`）は、そのまま `Core::step` に移す。
- **終了**: 次の順番にする。
  1. 画面が未保存のファイルを確認する。
  2. コアに終了を依頼する。コアは、作業中のエージェント、区切りの待ち合わせ、worktree の片付けを判定し、待つ理由か「終了してよい」を公開する。
  3. コアが今の `prepare_quit`（`src/app.rs:24041`）と同じ順番で、取り消しの確定、続きの予約、保存、言語サーバーの停止、アップデートの準備をする。
  4. 画面がウィンドウを閉じ、`on_exit`（`src/app.rs:32682`）でコアの停止を上限付きで待つ。CLI、バックグラウンドのコマンド、プロセスグループを止める順番は変えない。CEF はメインスレッドで最後に終了する。
- **アップデート**: 区切りで止めて再開する仕組み（`update_wait`）はコアに置く。終了の依頼が 2 回届いても、続きの予約と起動し直しは 1 回だけにする。
- **異常終了**: コアのスレッドが panic したら、画面だけを動かし続けない。操作を受け付けず、エラーを表示して終了を促す。

## 4. 移す順番

基本案から次の点を変えます。

- **設定、DB、予約のデータを先に移す。** チャンネルの保存も配達もこれらを使うため（`save_channel`、`update_holds`、`inbox_held`）。予約を進める処理は、作業を始める処理に依存するので後にする。
- **スレッドを分けるのは最後に 1 回だけにする。** 投稿と配達が互いを呼ぶため。

| 段階 | 範囲 | PR | 終わりの条件 | スマホに出る効果 |
| --- | --- | --- | --- | --- |
| 0. 準備 | 描画とそれ以外の分離（PR #80 で完了）。待ち時間を記録する計測を追加。スマホの接続中は「スレッド」「受信箱」「後で見る」を開く前から作っておく | 残り 1 | 画面が止まっていても、最後に作った 3 つの一覧がすぐ開く | **あり。** 3 つの一覧を待たずに開ける（画面が止まっている間の内容は止まる前の物） |
| 1. 境界 | `src/core/` に `Core`、`Command`、`Effect`、閲覧の状態、時計を作る。設定、DB、予約のデータを移す。`last_error` を `Result` に直す | 2 | 移した処理が `ctx`、`view`、`toasts` を直接使わない | なし |
| 2. チャンネルと投稿 | チャンネル、既読、後で見る、スレッド名、投稿の範囲の読み込み、アーカイブの片付け | 2〜3 | 投稿の保存と既読を、画面なしのテストで確認できる | なし |
| 3. エージェントと会話 | `Agent` を分割し、出来事、受け箱、配達、作業の開始、確認、worktree を移す | 3〜4 | 投稿 → 配達 → 作業 → 返信が、画面なしのテストで通る | なし |
| 4. 残りの処理 | 予約を進める処理、ステータス、終了とアップデート、スマホの待ち受けと `phone_*.rs` | 2〜3 | `Core::step` だけでスマホの一覧、送信、予約、終了が進む。`src/core/` に egui が無い | なし（まだ画面のスレッドで動く） |
| 5. 画面の置き換え | 画面が公開状態を読み、`Command` を送る形に、場所ごとに変える。一覧と受信箱 → チャンネルとスレッド → 会話と入力欄 → 設定とダイアログ | 4〜5 | 画面が `Core` を直接参照しない | なし |
| 6. スレッドの分離 | `Core` を専用スレッドへ移す。終了の手順を切り替える | 1 | 画面のスレッドを止めたまま、スマホで読み、投稿し、確認に答えられる | **目標を達成。** 描画もファイル選択も待たない |
| 7. 仕上げ | 開いた場所を、全体の公開を待たずにその場で返す。使わなくなった処理を削除する | 0〜1 | 段階 0 の計測で目標を満たす | 初めて開く会話が速くなる（推測） |

PR の件数は、上の行数と呼び出しの数からの見込みです。段階 5 は画面ごとに独立しているので、途中で機能追加やリリースを挟めます。

### 各段階のテスト

- **毎回**: 既存のテストを通す。`src/app.rs` には `#[test]` が 804 個あり、多くが `TanacodeApp` のフィールドを直接読むため、移した段階で `app.core.…` に直す。期待する結果は変えない。
- **1〜4**: egui の `Context` を作らずに `Core` を動かすテストを追加する。`src/core/` で egui を使ったら失敗するテストと、`Core` が `Send` であることをコンパイル時に確かめる 1 行も追加する。後者は、スレッドを分ける段階になって初めて問題が見つかるのを防ぐため。
- **5**: スクリーンショットのテスト（`src/app_screenshots.rs`）で見た目が変わらないこと、古い確認への回答を捨てること、送信中の二重送信が無いこと。
- **5 の前後**: `src/perf_bench.rs` で、1 フレームの時間と、長い会話を出力中の公開の費用を比べる。
- **6**: 画面を止めた状態でスマホの操作が進むこと、Mac とスマホの同時の操作が 1 つの順番になること、終了の各経路（通常、作業中、片付け中、アップデート）。

## 5. 状態の持ち主を 1 つに保つ方法

1. **コピーではなく移動する。** 1 つの PR で、フィールドを `TanacodeApp` から削除し、`Core` に追加する。両方に置いて同期する期間を作らない。
2. **段階 5 までは `TanacodeApp` が `core: Core` を 1 つだけ持つ。** スレッドは 1 本なので、置き換え前の画面は `self.core` を直接読める。`Deref` で隠さず、残っている直接の参照を検索で数えられるようにする。
3. **変更の経路を先に 1 つにする。** 段階 5 で場所ごとに直接の変更を `Command` へ替える。段階 5 の間は同じスレッドで呼び、届いた順に処理してから公開する。
4. **公開状態は書き換えられない型にする。** 画面が持つのは `Arc` の中身への参照だけ。入力中の文字のような画面だけの状態は、エージェントとチャンネルの ID をキーにして別に持つ。
5. **段階 6 で `Core` の値そのものをスレッドへ渡す。** 画面には参照が残らないので、直接触る処理が残っていればコンパイルが通らない。

## 6. リスクと決めてもらうこと

### リスク

| リスク | 対策 |
| --- | --- |
| スマホへの効果が遅い段階まで出ない | 段階 0 を先にリリースする。計測で困る待ちが残っていれば、段階 4 の後に B を挟むか再検討する |
| 長い会話で、公開状態を作る費用が大きい（推測） | 行ごとの `Arc` と、公開をまとめることで抑える。段階 5 の会話の PR の前に試作して測る。1 フレームの時間が今より悪くなるなら進めない |
| 開いた直後に届いた投稿が、閲覧の状態が届く前に通知される | 場所を開く操作と閲覧の状態を同じキューで送る。わずかなずれは残る |
| ほかの機能追加と `src/app.rs` で衝突する | 移動だけの PR と動作を変える PR を分け、移動の PR は短い間にマージする |
| 終了の経路で保存漏れや止め残しが出る | 段階 4 で画面なしのテストを揃えてから、段階 6 でスレッドを分ける |
| 段階 0 で 3 つの一覧を毎回作る費用（未計測） | 計測し、重ければ変わった時だけ作る |

### 決めてもらうこと

| 質問 | おすすめ | ほかの選択 |
| --- | --- | --- |
| 1. スマホが画面を完全に待たなくなるのは段階 6 でよいか | よい。段階 0 で困る場面の多くを先に減らし、寄り道せずに進める | 段階 4 の後に一時的なロック（B）を挟む。早く効果が出るが、PR が 1〜2 件増え、デッドロックの確認が必要になる |
| 2. Mac の画面で、操作の結果が 1〜2 フレーム遅れて出ることを許すか | 許す。文字の入力、スクロール、開閉は画面に残るので遅れない | 許さない場合は A を採用できず、B になる |
| 3. 移行中の大きな機能追加をどうするか | 段階 2〜4 の間は `src/app.rs` を大きく変える追加を控え、段階 5 からは並行する | 止めずに並行する。衝突の解消が増え、移行が長引く |

## 付録: フィールドの一覧

名前は 1 回ずつ現れます。フィールドを追加または移動したときは、この表ではなくコードを正とします。

### コアに移す（104）

| 種類 | フィールド |
| --- | --- |
| 保存と設定 | `db`、`data_dir`、`settings`、`model`、`templates`、`memo`、`workflows`、`presence`、`last_status`、`avatars_dir`、`stamps_dir`、`post_images_dir` |
| 接続とモデル | `rt`、`tx`、`rx`、`cli_status`、`claude_version`、`models_by_connection`、`models_pending`、`servers_asleep`、`models_known`、`lsp`、`outside_temp_dirs` |
| チャンネルと投稿 | `channels`、`saved`、`thread_names`、`post_archive`、`saved_posts`、`unflushed`、`unflushed_retry`、`deleted_far`、`edit_seq`、`prefix_edits`、`seen_unsaved`、`seen_retry`、`inbox_read_failed`、`ask_refusals` |
| エージェントと配達 | `archived_agents`、`archived_channel_count`、`next_agent_id`、`failed_reads`、`resume_inbox`、`stalled_inboxes`、`queue_ends`、`works`、`plan_mode_notes`、`folder_nudged`、`review_comments`、`walkthroughs`、`background`、`task_stopping`、`terminals`、`browsers`、`usage_files_at`、`awake` |
| worktree とアーカイブ | `preparing_worktrees`、`preparing_notes`、`worktree_prepares`、`checked_interrupted_prepares`、`cleaning_worktrees`、`worktree_cleanups`、`archive_prune_at`、`pruning`、`prune_round`、`last_prune_report`、`prune_preview`、`prune_gate`、`delete_jobs`、`deleting`、`deleted_channels`、`archive_deletes` |
| 予約 | `scheduled`、`schedule_checked`、`schedule_refused`、`schedule_cache`、`schedule_post_cache`、`wakeup_origins`、`wakeup_revision`、`usage_resume_bases`、`usage_resume_seq` |
| スマホ | `remote_auth`、`remote_server`、`push_sender`、`remote_app`、`remote_user_icon`、`phone`、`phone_talk`、`phone_tools`、`phone_sends`、`remote_published`、`remote_opened`、`remote_resync`、`remote_resynced_at` |
| 終了とアップデート | `updater`、`update_wait`、`update_relaunch`、`update_resumes`、`wait_after`、`quit_plain`、`quit_after_cleanup`、`quit_after_cleanup_sent`、`quit_busy_ok`、`relauncher`、`reaping` |

### 分割が必要（36）

| 種類 | フィールド |
| --- | --- |
| エージェント | `agents` |
| 選択中の相手 | `active` |
| 知らせ | `toasts`、`last_error`、`notices`、`attention` |
| 文言と時刻と再描画 | `l`、`ctx`、`clock` |
| 閲覧の状態 | `window_focused`、`read_bottom` |
| 投稿の範囲の読み込み | `window`、`window_wants`、`window_generation`、`head_retry_at`、`head_settled`、`shrink_wanted`、`widened`、`trim_wanted`、`trim_due`、`trim_retry` |
| 書きかけと添付 | `drafts`、`draft_seen`、`draft_image_files`、`inserted_text`、`attachments`、`attached_saves`、`pastes`、`quotes` |
| 画面とスマホの両方で使う部品 | `translations`、`phone_diagrams`、`post_files`、`plugin_panel`、`importing`、`import_events`、`import_generation` |

### 画面に残す（138）

`_wake_installed`、`shown_place`、`row_heights`、`row_heights_epoch`、`context_window_input`、`credential_site_input`、`credential_link_input`、`browser_host_input`、`browser_host_error`、`http_login_input`、`browser_ask_reason`、`claude_path`、`claude_settings`、`claude_settings_roots`、`judge_connection_pending`、`settings_page`、`connection_form`、`app_menu`、`focus_pane`、`menu_queue`、`ime_composing`、`last_focused`、`composing_in`、`escape`、`view`、`open_thread`、`member_folders`、`channel_input`、`thread_input`、`naming_thread`、`thread_list`、`thread_scroll`、`channel_draft`、`agent_profile`、`agent_edit`、`kept_drafts`、`channel_edit`、`members_open`、`add_agents`、`profile`、`profile_step`、`welcome_height`、`settings_profile`、`inbox_filter`、`scroll_to_post`、`scroll_to_root`、`flash`、`own_post`、`focus_composer`、`last_threads`、`last_await`、`thread_work_shown`、`top_line`、`thread_line`、`notice_clicks`、`pr_links`、`pr_results`、`pending_thread_line`、`channel_tops`、`user_scrolled`、`spacer_heights`、`pin`、`system_stats`、`system_rx`、`focus_window`、`activation`、`renaming`、`focus_renaming`、`memo_view`、`overview_view`、`remote_form`、`click_shield`、`shield_focus`、`licenses_page`、`day_clock`、`quit_dialog`、`quit_anyway`、`quit_busy_dialog`、`search`、`quick_open`、`quick_switch`、`search_mode`、`post_search`、`unread_only`、`scm`、`git_marks`、`card_forms`、`schedule_custom`、`schedule_texts`、`walk_view`、`attached_shown`、`picked`、`terminal_active`、`avatar_textures`、`post_image_files`、`viewing_image_file`、`explorer_marks`、`sent_file_textures`、`sent_file_agent`、`stamp_textures`、`stamp_window`、`editing_post`、`deleting_post`、`removing_connection`、`removing_device`、`removing_key`、`resetting`、`reset_drawn`、`viewing_image`、`exporting`、`mcp_config`、`mcp_secret_input`、`mcp_key_input`、`mcp_key_error`、`mcp_secret_error`、`mcp_secret_saved`、`mcp_token_saved`、`file_refs`、`command_list`、`trash_confirm`、`archive_window`、`tab`、`side`、`center`、`workbench_single`、`context_by_size`、`task_open`、`todo_cache`、`todo_open`、`task_cache`、`browser_address`、`browser_pick`、`browser_pick_at`、`focus`、`explorer`、`editor`、`logo`、`logo_text`

### テスト専用（7）

`trim_wait`、`channel_scroll_to`、`os_notices`、`push_notices`、`screenshot_page`、`fake_page_view`、`page_releases`
