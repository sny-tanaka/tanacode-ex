# 今の画面の写真

今の tanacode-ex の画面の写真です。

- 大きさは 1440×900 で、Retina と同じく 2 倍の画素（2880×1800）で描いています。
- 本物のアプリは起動せず、egui_kittest で画面の外に描いています（`src/app_screenshots.rs`）。
  書体は本物と同じ、同梱の Lato と Noto Sans JP です。
- 中のデータ（チャンネル「invoice」、エージェント @master・@coder・@reviewer・@designer、投稿やメモ）は架空のものです。
- 撮り直すときは `cargo test screenshots -- --ignored` を動かします。環境変数で、撮る物を絞れます。
  - `SHOTS`: 撮る場面の名前（コンマ区切り。`SHOTS=02-channel,03-thread`）。無ければ全部。
  - `SHOTS_OUT`: 書き出す場所。無ければこのフォルダ。
  - `SHOTS_WIDTH`: ウィンドウの幅（`1100` がウィンドウの最小の幅）。狭いウィンドウで字が切れないかを見るときに使います。
  - `SHOTS_HEIGHT`: ウィンドウの高さ（ふだんは 900）。低いウィンドウで左下の利用枠や確認のカードが切れないかを見るときに使います。

| ファイル | 画面 |
|---|---|
| `01-welcome.png` | 初めての起動（接続もチャンネルも無いとき） |
| `01b-welcome-profile.png` | 初めての起動の 1 番目のステップ「名前とアイコンを決める」。アイコン・名前の欄（はじめの値は氏名から作った候補。写真は架空の名前）・右下に「後で決める」と「この名前を使う」。先のステップは番号と見出しだけ |
| `01b-welcome-profile-en.png` | 同じ画面の英語 |
| `01c-welcome-profile-decided.png` | 名前を決めたあと。ステップは 1 行（チェック・名前・「変更」）になり、次の「接続を登録」が開く |
| `02-channel.png` | チャンネル。投稿・まとめた続き・スタンプ・スレッドのまとめ・答えた質問のカード・実行の確認のカード。右は概要（チャンネルのメモ）と、エディタの Markdown のプレビュー |
| `02ad-overview-adding.png` | 概要の「覚えておくこと」の見出しの ＋ を押して、追加の欄を開いた形 |
| `02g-channel-departed-author.png` | 古いアーカイブとして消したエージェントの投稿（いちばん下）。名簿に残した名前と顔で出し、同じ名前の今のエージェントがいるので、名前の横に「退出」の印（Logout。乗せると説明）を付けて見分ける |
| `02h-channel-unread.png` | 未読の形。一覧の「invoice」「docs」は人へのメンションの数の印（`BLUE`）、「design」はメンションでない新しい投稿で題の太字だけ。開いた「invoice」は、開いたときの最初の未読の前に「ここから未読」の線を引き、そこまで動かしている（一番下ではないので、右下に「最新へ戻る」） |
| `02h-channel-unread-en.png` | 同じ画面の英語 |
| `02i-inbox.png` | 受信箱（未読だけ）。左の列の頭の「受信箱」の行（At。対応待ちがあるので数の印は `WARN`）を選んだ所。行は種類のアイコン → 書いた人のアバター → 本文の頭（主）と、その下に「書いた人 · 場所」（補助）。対応待ち（Warning `WARN`）を上に固め、いちばん上は @designer の 1 対 1 の会話のブラウザでの操作待ち（時刻なし・押すとその会話）、次にチャンネルの確認のカード。その下に未読のメンション（At `MENTION`・本文の太字）を新しい順。右上で「未読だけ／すべて」を切り替える |
| `02i-inbox-en.png` | 同じ画面の英語 |
| `02j-inbox-all.png` | 受信箱（すべて）。「未読のみ」には出ない、読んだメンション（docs の 1 件目。太字でない）と、あなたの投稿に @coder が付けたスタンプ（AddStamp・「LGTM · 本文」。時刻は付いた投稿の時刻）も並ぶ |
| `02k-quick-switch.png` | ⌘K の名前で移動するダイアログ（何も打っていない形）。受信箱（At）→ チャンネル（Hash。未読のメンションがあれば右にその数）→ チャンネルのエージェント（アバター。右に属するチャンネル）→ エージェント定義（ダイアログの下へスクロールした所）の順。左の列の「チャンネル」の見出しの ＋ の左に、「未読のみ」の切り替え（Filter） |
| `02k-quick-switch-typed.png` | 同じダイアログで「de」と打った形（⌘P と同じあいまい一致で、一致の良い順） |
| `02k-quick-switch-en.png` | 同じダイアログの英語 |
| `02l-list-unread-only.png` | 左の列を「未読のみ」にした形（切り替えは紫）。docs を読み終えたので隠れ、未読のある invoice と design だけが残る |
| `02m-post-search.png` | 右の「検索」のタブを「投稿」にして「税率」で探した形。見出しの右で「ファイル／投稿」を切り替え（アイコンだけ）、上に検索の欄・チャンネル・書いた人・「アーカイブしたチャンネルも検索」、下に件数と結果の行（書いた人のアバター → 「書いた人 · 場所」と本文 → 右に時刻）。押すとその場所を開いてその投稿まで送る |
| `02m-post-search-en.png` | 同じ画面の英語 |
| `02m-post-search-author.png` | 書いた人を @master にして絞った形 |
| `02m-post-search-empty.png` | 何も打っていない形（探し方の説明） |
| `02n-list-drafts.png` | 下書き。design と docs に書きかけてから invoice に戻った形。design の行の右に鉛筆の印、docs は未読のメンションの数を右端に、鉛筆をその左に並べる。invoice の入力欄は空 |
| `02n-list-drafts-en.png` | 同じ画面の英語 |
| `02o-inbox-saved.png` | 受信箱の「後で」。invoice の投稿 3 つに「後で見る」の印。知らせる時刻を入れた物（Bell）が先、印だけの物（Bookmark）が次、済みにした物（Check）が下。行は受信箱と同じく本文が主で、「書いた人 · 場所」が補助（知らせ待ちと済みは頭に言葉） |
| `02o-inbox-saved-en.png` | 同じ画面の英語 |
| `02q-post-remind-custom.png` | 投稿の「…」→「リマインダーを設定」→「日時を指定…」で開く、日時の欄のポップオーバー（予約と同じ欄。時刻を打った形） |
| `02s-mention-hover.png` | チャンネルの投稿の中の「@coder」に乗せた形。字の色の下線と、ツールチップ「@coder を開く」（押すと、左の一覧で押したときと同じ会話を開く。手の形のカーソルは写らない） |
| `02s-mention-hover-en.png` | 同じ画面の英語 |
| `02p-drafts.png` | 下書きの一覧（左の列の「スレッド」のすぐ下の「下書き」）。invoice のスレッドに貼り付けのチップだけ、docs と design のチャンネル直下に書きかけ |
| `02p-drafts-en.png` | 同じ画面の英語 |
| `02y-channel-attached-files.png` | 画像でないファイルを添えた形。投稿には画像の下に表・PDF のカード（種類のアイコン・名前・大きさ・保存）と、消えたファイルのカード。入力欄には画像・CSV・写している途中の動画のチップ（終わるまで送信は無効）（`cargo test screenshots_attached_files -- --ignored`） |
| `02y-channel-attached-files-en.png` | 同じ画面の英語 |
| `02z-attached-image-viewer.png` | 写して添えた画像を拡大したダイアログ。縦に長い画像（四辺に色の縁を付けた見本）が、見出しと下の操作の帯の間に切れずに収まる |
| `04u-agent-attached-files.png` | エージェントとの 1 対 1 で、ログのファイルを添えて頼んだ会話（依頼のすぐ下にファイルのカード） |
| `02ab-channel-marks.png` | 色の見分けの見本（チャンネル）。確認のカードの付いた自分宛ての投稿に、自分宛て（黄）・ほかの人宛て（青の地）・URL（青）・コード（オレンジ）・エディタで開くパス（紫）を並べる |
| `02ac-path-hover.png` | エージェントの投稿の中のファイルのパスに乗せた形。字の色の下線と、開く場所（そのエージェントの worktree）のツールチップ。無いファイル（src/none.ts）は色が付かない |
| `02ac-path-hover-gone.png` | 書いたエージェントの作業フォルダが無いとき。チャンネルのフォルダのファイルを開くことを、場所の下に添える |
| `02ac-path-hover-gone-en.png` | 同じ画面の英語 |
| `04v-agent-marks.png` | 色の見分けの見本（1 対 1）。同じ並びに、エディタで開くパス（紫）を足した返事 |
| `04w-agent-tool-open.png` | ツールのカードを開いた形（検索の出力と、書いたファイルの差分）。中の面がカードの地と見分けられるかを見る |
| `04wa-agent-tool-open-long.png` | 会話の一番下で、差分も出力も長いツールのカードを押して開いた所。押した見出しは押した場所に残り、右下に「最新へ戻る」が出る（低いウィンドウは `SHOTS_HEIGHT=600`） |
| `05ae-permission-and-question.png` | 入力欄の上に、許可と質問（選択肢 4 つ）のカードが重なった所。選択肢は中で切れず、積んだ所ごとスクロールする（低いウィンドウは `SHOTS_HEIGHT=600`） |
| `05ae-permission-and-question-below.png` | 同じ所を下まで送った形 |
| `03-thread.png` | スレッドを開いた状態（会話の列の右に分かれて開く） |
| `03d-thread-unread.png` | 人が始めたスレッドを開いた所。前からある返信のあと、最初の未読の返信の前に「ここから未読」の線。左のチャンネルの列では、人が返信して加わった @coder のスレッドのまとめに、新しい返信の数の印（`BLUE`）と「新しい返信」 |
| `03e-thread-named.png` | 名前を付けたスレッド。見出しの題が名前になり、右に「名前を変更」（Rename）と閉じる ×。左の狭いチャンネルの列では、スレッドのまとめの上の段に名前（下の段に返信の数とメンションの印） |
| `03e-thread-named-en.png` | 同じ画面の英語 |
| `03f-thread-naming.png` | 「名前を変更」を押して、見出しが名前の欄・✓・× だけに変わった所（✓ か Enter で決め、× か Esc で名前をやめる。スレッドを閉じる × は出さない） |
| `03g-channel-thread-named.png` | スレッドを閉じて、チャンネルの列が広いときのスレッドの名前 |
| `03i-threads.png` | スレッドの一覧（左の列の受信箱のすぐ下の「スレッド」）。最後の返信が新しい順に、名前（無ければ元の投稿の書き出し）・「書いた人: 最後の返信」・「#チャンネル · 返信の数 · 時刻」。上から、人へのメンションが未読（数の印）・新しい返信が未読（点）が 2 つ・読み終えた物（太字でない） |
| `03i-threads-en.png` | 同じ画面の英語 |
| `03j-threads-empty.png` | スレッドの一覧の空の形 |
| `03h-inbox-thread-name.png` | 受信箱の補助の字に、スレッドの名前（「#invoice › スレッド「税率の計算の直し」」） |
| `02k-quick-switch-threads.png` | ⌘K のダイアログに、名前の付いたスレッド（Thread。右にチャンネル）が並ぶ所 |
| `04-agent-conversation.png` | エージェントの会話。メンションで届いた依頼・ツールのまとまり（開いた状態）・ファイルの編集の確認のカード（差分）・作業中の入力欄（流れる枠と中断のボタン）。右はエクスプローラー |
| `04d-agent-thinking-folded.png` | エージェントの会話の考え（既定で畳む）と補足の行（hooks の結果・警告・知らない出来事） |
| `04e-agent-thinking-open.png` | 同じ会話で、最初の考えと hooks の結果を押して開いた状態 |
| `04f-agent-tasks.png` | 右の「タスク」のパネル（動いているコマンド・委任・ワークフロー。ワークフローのカードを開いて図を出した状態）。パネルを開いている間は入力欄の上のタスクのトレイを出さない |
| `04g-list-state-marks.png` | 左の一覧の状態の印（@coder は作業中、@reviewer は裏の作業待ちの Terminal、@designer はブラウザでの操作待ちの Globe） |
| `04g-list-state-marks-en.png` | 同じ画面の英語（言葉の長さを確かめる） |
| `04h-list-browser-selected.png` | 選んでいる行（紫の地）がブラウザでの操作待ちのとき |
| `04i-agent-todo-folded.png` | 入力欄の上のやることのトレイ（畳んだ形。進み具合といま取り組んでいるカード）。下にタスクのトレイ |
| `04j-agent-todo-open.png` | 同じトレイを開いた形（済み・いま・まだの印でカードを並べる） |
| `04k-workflow-graph-many.png` | タスクのパネルでワークフローのカードを開いた図（段を列・エージェントを箱。4 段・1 つの段に 16 のエージェント（12 まで出して「ほか 4 件」）・失敗と前回の結果を含む。幅が足りない分は横にスクロール） |
| `04l-workflow-graph-wide.png` | 同じ図で、右のパネルを広げた形。今の段（Verify）が見えるよう列の境目まで寄せ、左に続きがある所は薄くなる。図が収まらないので、下に乗せていなくても見えるスクロールバーが出る |
| `04n-agent-imported.png` | 既存の Claude Code の会話を取り込んだあとの @claude の会話。コマンドの記録（補足の行「コマンド: /model」）・依頼・考えの行・応答（「Claude Code · claude-opus-5-5」）・ツールの行・画像を取り込めない知らせの行が並ぶ。次の依頼で同じ会話を --resume で続ける（会話ログは一時フォルダ） |
| `04o-agent-stopping.png` | 人が「停止」を押して、CLI がターンを終えるのを待っている間。会話の行に止めるのアイコンと「停止しています…」と「もう一度停止を押すと、待たずにすぐ停止します」、左の一覧の行と下の帯にも「停止しています…」。確認のカードは押せず、見出しの「確認待ち」も出さない |
| `04p-agent-offline.png` | オフラインのエージェント。Claude Code の @master・@writer と Codex の @reviewer の行の右に電源のアイコン、2 段目に「オフライン」。@master の見出しの右に電源のボタン（押すとオンラインにする。5 つ目の操作なので、アーカイブは「その他」に入る）。確認待ちの @coder と、worktree を用意している @designer にはオフラインを出さない |
| `04r-agent-remote-connected.png` | Remote Control でつながっているエージェント。左の一覧の @master（オンライン）のアイコンの左下にスマホの形の印（右下のマスターの印と並ぶ。色だけで分けない）。乗せると「Remote Control でつながっています」 |
| `04s-agent-remote-request.png` | スマホ・claude.ai から来た依頼を引き取った会話。スマホの印の補足の行「Remote Control: スマホ・claude.ai から依頼が来ました」（文は出さない）のあとに、人の発言の吹き出しに依頼の文が 1 回だけ入り、確認を通って動いたツールの行（編集・書き込み）と答えが続く |
| `04s-agent-remote-request-en.png` | 同じ会話の英語の画面（補足の行の見出しは、保存した文言の鍵から今の言葉で引く） |
| `04q-agent-connecting.png` | 手でオンラインにして CLI を起こしている途中。@master の行に動いている印と「接続しています…」、見出しの電源のボタンは押せない（乗せると「接続しています…」） |
| `04m-agent-sent-files.png` | エージェントが `send_file` で渡したファイルのカード（「@writer から届いたファイル」）。上のカードは添え書きと、画像（絵と名前・フォルダの行）と Markdown の行。下のカードはフォルダを指したので「送信できませんでした（フォルダは送信できません）」の印が付き、絵は出さない（許可のカードの無い会話。場所は一時フォルダ） |
| `05a-agent-question.png` | エージェントからの質問のカード（1 つ選ぶ質問と、いくつでも選べる質問）。チャンネルマスターに聞いたが、あなたが決めることとして回ってきたわけを見出しの下に 1 行添えた形。右はソース管理（エージェントの worktree で変更が無いとき）とエディタ |
| `06a-search.png` | 検索のパネル（結果あり） |
| `06b-source-control.png` | ソース管理のパネル（ステージ済みの変更と変更） |
| `06b-source-control-tree.png` | 同じソース管理のパネルを、見出しの Segmented でツリーにしたところ（フォルダが先・子が 1 つのフォルダはまとめる。フォルダの行に乗せると中のすべてをステージ・破棄できる） |
| `06c-memo.png` | メモのパネル（決定事項・いまの状態・やること） |
| `06d-context.png` | コンテキストのパネル |
| `06e-agent-settings.png` | エージェントの設定のパネル |
| `06f-terminal.png` | ターミナル（まだ開いていないとき） |
| `06g-browser.png` | ブラウザ（まだ開いていないとき） |
| `06k-browser-mirroring.png` | ブラウザ: スマホの遠隔の画面にタブを映している間の知らせ（`cargo test screenshots_browser_mirroring -- --ignored`） |
| `06l-browser-width-errors.png` | ブラウザのツールバー: ページの幅を「スマホ」にし、コンソールのエラー 3 件がある形。右の広い所が狭いので、幅・エラー・↗・開発者ツールを「…」のメニューに畳み、「…」に数の印を出す（`cargo test screenshots_browser_width_errors -- --ignored`） |
| `06m-browser-width-errors-wide.png` | 同じ形を 1920 のウィンドウで。右の操作を並べ、エラーのボタンに数の印を出す |
| `06n-browser-width-errors-narrowest.png` | 同じ形を 1332 のウィンドウで。ブラウザの列がいちばん狭い（約 240）ときで、「…」に畳んでもアドレス欄は約 80 しか残らない |
| `06o-browser-operating.png` | ブラウザ: エージェントがページを操作している間の帯。ぐるぐると流れる文字の「@master が操作中」、補足（`TEXT_SECONDARY`）に「クリック」（区切りの記号は無い。1920 のウィンドウ。`cargo test screenshots_browser_operating -- --ignored`） |
| `06p-browser-pick.png` | ブラウザ: ツールバーの「要素を選択」（Pointer）が入（紫）で、ページの要素を選んでいる途中。案内の帯「ページの要素をクリックしてください（Esc でキャンセル）」と、ページの上の枠と札（「button.pay  160×40」）。チャンネルの入力欄には、前に選んだ要素の文（見出し・セレクタ・テキスト・HTML のコードブロック）と、要素のまわりを切り出した画像が入っている（1920 のウィンドウ。`cargo test screenshots_browser_pick -- --ignored`。撮影には CEF のビューが無いので、ページと枠・札はテストだけの見本を描いている） |
| `06q-explorer-claude-settings.png` | エクスプローラーの末尾の「Claude の設定ファイル」。Claude Code が読み込む設定ファイルを強い順（管理者・ローカル・プロジェクト・ユーザー）に、名前の右に段を添えて並べる。開いているプロジェクトの `.claude/settings.json` の行を選んでいる（読む場所は一時フォルダ） |
| `06r-explorer-outside-files.png` | エクスプローラーのツリーの下の「外で読み書きしようとしたリポジトリ」「外で読み書きしようとしたファイル」。外の git のリポジトリ（開いて中身を出した）と、リポジトリに入っていないファイル 2 つ。どれもファイルのツールが断ったので、右に鍵の印が付く（場所は一時フォルダ） |
| `06h-markdown-preview.png` | エディタで Markdown をプレビューしたところ |
| `06v-walkthrough.png` | エディタの下のウォークスルーの吹き出し。明るい面（`BG_SURFACE`）の上でも、文の中のコードとほかの人へのメンションの地が見え、URL と見分けられるかを見る |
| `06w-walkthrough-260x500-short.png` ほか | 吹き出しだけを、狭い幅（260・350）と広い幅（700）、ふつうの高さ（900）と低い高さ（500）、短い題と説明（`-short`）と長い題と説明（`-long`）、日本語と英語（`-en`）で並べる。何番目か（1/2）はいつも全部見え、題だけが「…」で切れる。長い説明は中でスクロールし、下のボタンは枠の中に残る（`cargo test screenshots_walkthrough_narrow -- --ignored`） |
| `06i-quick-open.png` | ⌘P（ファイル名で探して開く） |
| `06k-git-marks.png` | エクスプローラーとエディタの git の印。ファイル名の色（変えた `WARN`・追跡していない `OK`）、ブランチで足した・変えたファイルの右の A・M、中に変更のあるフォルダの点、タブの点、行番号の左の 2px の印（変えた行 `WARN`・足した行 `OK`・消した所 `DANGER`） |
| `06s-pdf-not-ready.png` | エディタの PDF のタブで、内蔵ブラウザの準備がまだのとき（写真では CEF を始めないので、この出し方になる。本物のアプリでは、組み込みの PDF ビューアをタブいっぱいに重ねる） |
| `06t-pdf-too-large.png` | 50MB を超える PDF を開いたとき（開かずに、大きさと上限を出す） |
| `06u-markdown-mermaid-not-ready.png` | Markdown のプレビューの mermaid で、図を描く内蔵ブラウザの準備がまだのとき（写真では CEF を始めないので、コードのまま出して、下に赤い小さな字でわけを出す。本物のアプリでは、描いた図に差し替わる） |
| `06m-editor-drop.png` | Finder からファイルをエディタの上へドラッグしているところ（落とせる間はエディタを紫の 2px の線で囲む。落とすとエディタで開く） |
| `07a-dialog-channel-create-1.png` | ダイアログ: チャンネルを作る（1 段目） |
| `07b-dialog-channel-create-2.png` | ダイアログ: チャンネルを作る（2 段目、エージェントの人数） |
| `07c-dialog-agent-edit.png` | ダイアログ: エージェントを編集（接続 → モデル → エフォート） |
| `07d-dialog-members.png` | ダイアログ: メンバー |
| `07e-dialog-add-agents.png` | ダイアログ: エージェントを追加 |
| `07g-dialog-delete-post.png` | ダイアログ: メッセージを削除（確認） |
| `07h-dialog-export.png` | ダイアログ: 作業を書き出す |
| `07i-dialog-profile.png` | ダイアログ: 自分のプロフィール |
| `07j-dialog-stamps.png` | ダイアログ: スタンプ |
| `07k-dialog-agent-template.png` | ダイアログ: エージェント定義の編集 |
| `07l-dialog-trash.png` | ダイアログ: ゴミ箱に入れる（確認） |
| `07m-dialog-quit-busy.png` | ダイアログ: 作業中のエージェントがいます（終了するとき） |
| `07r-dialog-archived-agents.png` | ダイアログ: アーカイブしたエージェント（worktree の残っている行に「worktree を削除」） |
| `07s-dialog-members-make-master.png` | メンバーのダイアログで、マスターでないメンバーの行に乗せ、チャンネルマスターにするボタン（Crown）のツールチップを出した形（`cargo test screenshots_member_swap -- --ignored`） |
| `07t-dialog-members-make-master-busy.png` | 同じ行で @coder が作業中のとき。王冠は押せない形で、ツールチップに理由を出す |
| `07v-dialog-import.png` | ダイアログ: 既存の会話を開く。Claude の接続が 2 つあるので、上の段は 接続（色の点つき）・入れるチャンネル（今見ているチャンネル）・検索の順。候補の行は題と、作業フォルダ・更新時刻で、2 行目を選んでいて（紫）、右下の「取り込む」が押せる。左の列の「新規チャンネル」の下に入口（場所は一時フォルダ） |
| `07u-dialog-members-master-toggles.png` | メンバーのダイアログのマスターの行の下の設定（入にした「メンション以外にも反応する」。実行許可にはいつも答えるので、その切り替えは無い）。情報アイコンに乗せてくわしい説明を出した形（`cargo test screenshots_master_toggles -- --ignored`） |
| `08a-settings-connections.png` | 設定画面: 接続 |
| `08b-settings-general.png` | 設定画面: 一般 |
| `08c-settings-permissions.png` | 設定画面: 権限（エージェントに渡すツールの群の入り・切りと、確認なしで通すツール） |
| `08d-settings-remote.png` | 設定画面: 遠隔操作 |
| `08e-settings-tool-group-off.png` | 設定画面: 権限で、内蔵ブラウザのツールを外した形（常に許可の内蔵ブラウザの行は選べない） |
| `08f-settings-browser-hosts.png` | 設定画面: 権限の「エージェントが内蔵ブラウザで確認なしに使えるサイト」。既定の先（「既定」のタグ）・足した 2 つ（外すボタン）・書き方の違う入力（`*.com`）のエラー（`cargo test screenshots_settings_browser_hosts -- --ignored`） |
| `08g-settings-output-folders.png` | 設定画面: 権限の「エージェントが確認なしに書き込めるフォルダ」。登録した 1 つ（外すボタン）と、登録できない入力（`.claude/agents`）のエラー（`cargo test screenshots_settings_output_folders -- --ignored`） |
| `08h-claude-version-older.png` | ステータスバーの Claude Code のバージョンの印。動作を確かめたバージョンより古い CLI のとき（ArrowDownCircle とバージョンを `DANGER` で。乗せると理由が出る） |
| `08i-claude-version-tip.png` | 同じ印に乗せて、確かめたバージョンと比べた理由（ツールチップ）を出した形 |
| `08j-claude-version-settings.png` | 同じとき、設定の接続のページの Claude Code CLI の欄に、印と理由を出した形 |
| `08k-settings-archive-retention.png` | 設定画面: 一般の「古いアーカイブの自動削除」の選ぶ一覧を開いた形。日数（7・30・90・消さない）ごとに、今なら消えるアーカイブ（チャンネルと、生きているチャンネルの中でアーカイブしたエージェント）の数を添える（30 日を選んでいて、40 日前と 120 日前のアーカイブしたチャンネル・最後に動いた時刻が読めないアーカイブしたチャンネル・50 日前にアーカイブしたエージェントがあるとき。数は片付けと同じ判定で数える） |
| `08l-settings-archive-retention-next.png` | 同じとき、一覧を閉じた形。下に、次の片付けで消えるもの（チャンネルは `#名前`、エージェントは `@名前`）と、消す頃だが残すもののわけごとの数を並べる |
| `08m-settings-profile-colors.png` | 接続の色。Claude の接続が 2 つ（仕事・個人）あるので、設定の接続の一覧の名前の横と、ステータスバーの接続名の横に色の点が出る（Claude 以外の接続には出さない。背景は染めない） |
| `08n-settings-profile-color-pick.png` | 同じとき、仕事の接続を直す欄まで下へ送った形。色を選ぶ 6 つの丸が並び、今の色に、丸に沿った細い紫の輪と中のチェックが付く（キーボードのフォーカスは別の、外側に離した共通の輪） |
| `08p-settings-remote-control.png` | Claude Code の接続を直す欄の「Remote Control」。スマホのアイコンと見出し、その下に「Remote Control を有効にする」のチェック（入れた形）と説明 1 行。乗せると詳しい説明（つなぐエージェント・必要なログイン・閉じたときの扱い）が出る |
| `08o-settings-live-idle.png` | 設定の一般のページの「自動でオフラインにするまでの時間」の選ぶ一覧を開いた形。電源のアイコンで 5・15・30（既定・選んでいる）・60・120 分・オフラインにしない が並ぶ |
| `08q-settings-profile.png` | 設定画面: プロフィール（自分の名前とアイコン。案内のステップと同じ欄） |
| `08r-settings-profile-taken.png` | 同じページで、エージェントと大文字と小文字だけが違う名前を入れた形。欄の枠と下の理由が `DANGER` で、見本は今の名前のまま |
| `09a-menu-channel-row.png` | 右クリックのメニュー: チャンネルの行 |
| `09b-menu-agent-row.png` | 右クリックのメニュー: エージェントの行 |
| `09c-menu-status.png` | 在席のメニュー（左下の自分の行を押したとき） |
| `09d-menu-stamp-picker.png` | スタンプ選び（投稿に乗せたときの操作の帯も見える） |
| `09e-mention-suggestions.png` | `@` のメンバーの補完（入力欄のフォーカスのグラデーションも見える） |
| `09g-menu-thread-name.png` | 右クリックのメニュー: スレッドの見出し（名前を変える・消す） |
| `09f-motion-steps.png` | 作業中の動き（スピナー・入力欄の流れる枠・「作業中…」の文字）を、描き直す 1 回ごとに左から 6 回分並べた物。上の段は前の毎フレーム（1/60 秒ごと）、下の段は今の間隔（ぐるぐる 1/30 秒・流れる色 1/20 秒）。1 回に進む量が小さく、流れ方が変わって見えないことを確かめる |
| `10a-composer-working-empty.png` | 作業中で欄が空の入力欄（中断と、押せない送信。`cargo test screenshots_queue -- --ignored`。入力欄のまわりの切り抜きは、10a〜10e とも `-crop.png`） |
| `10b-composer-working-filled.png` | 作業中で文がある入力欄（右端に送信、その左に中断） |
| `10c-composer-queue.png` | 順番待ちの依頼が 3 つ（2 つ目は画像つきで、左に Paperclip） |
| `10d-composer-queue-narrow.png` | 会話の列をいちばん狭くした順番待ち（長い文は「…」で切る） |
| `10e-composer-queue-failed-narrow.png` | 前の作業が失敗したので止めた順番待ち（見出しの右に、わけと「開始」。列はいちばん狭い） |
| `11a-usage-week-model.png` | 左下の利用枠のカード: Claude が週と Fable（5h の無いプラン）、Codex が 30 日の枠 1 つ（`cargo test screenshots_usage_cards -- --ignored`。左の列の下の切り抜きは、11a〜11e とも `-crop.png`） |
| `11b-usage-five-hour.png` | Claude が 5h・週・Fable、Codex が 5h・週 |
| `11c-usage-near-full.png` | 80%（黄と Warning）と 100%（赤と ErrorCircle） |
| `11d-usage-two-accounts-narrow.png` | 左の列をいちばん狭くして、Claude の接続が 2 つ（名前の左に色の点） |
| `11e-usage-one-each.png` | Claude と Codex に枠が 1 つずつ（カードが横に 2 枚。接続の種類で輪の色が違う） |
| `12a-working-empty-<幅>.png` | スマホ: 作業中で欄が空（「停止」と、押せない「送信」）。12a〜12e は幅 393・320・852 の 3 枚ずつで、`cargo test スマホのページを書き出す -- --ignored` で書き出した本物のページを、偽の Mac につないだ Chrome で撮った物 |
| `12b-working-filled-<幅>.png` | スマホ: 作業中で文がある（「停止」と「送信」） |
| `12c-queue-<幅>.png` | スマホ: 順番待ちが 3 つ（2 つ目は添付つき） |
| `12d-queue-failed-<幅>.png` | スマホ: 前の作業が失敗して止めた順番待ち（「開始」） |
| `12e-offer-<幅>.png` | スマホ: 途中で閉じた作業の帯（「中断したままにする」「再開」）と順番待ち |
| `13a-quote-channel.png` | 引用返信: 投稿に乗せた帯（左から 2 つ目が引用）・引用の付いた投稿の箱・入力欄の札。13a〜13j は `cargo test screenshots_quote -- --ignored` |
| `13b-quote-thread.png` | スレッドの中の箱と札 |
| `13c-quote-thread-1100.png` | 幅 1100 のウィンドウの、狭いスレッドの列（箱は 2 段） |
| `13d-quote-deleted.png` | 引用した元を消したとき |
| `13e-quote-thread-1100-en.png`・`13f-quote-channel-en.png` | 同じ画面の英語 |
| `13g-quote-menu.png` | 投稿の右クリックのメニュー |
| `13h-quote-flash.png` | 箱を押して着いた投稿が光っている所 |
| `13i-quote-narrow-channel.png` | 幅 260 の列（スレッドを開いたチャンネルの側）の箱と札 |
| `13j-quote-marks.png` | 自分宛ての行（薄い黄）の中の箱と、コード（オレンジ）・メンションの見分け |
| `13k-quote-paths.png` | 引用の箱とファイルのパス。箱の書き出しの中のパスは字のまま、本文の中のパスは紫 |
| `14a-direct-quote.png` | エージェントとの 1 対 1 の引用返信: 返事（すぐ上がツールの行）に乗せて出る引用のボタン・引用の付いた発言の箱・入力欄の札。14a〜14j は `cargo test screenshots_direct_quote -- --ignored` |
| `14b-direct-quote-menu.png` | 返事の右クリックのメニュー |
| `14c-direct-quote-queue.png` | 順番待ちの、引用の付いた依頼（左に Quote） |
| `14d-direct-quote-narrow.png` | 会話の列がいちばん狭いとき |
| `14e-direct-quote-gone.png` | 引用した発言が会話に残っていないとき |
| `14f-direct-quote-flash.png` | 箱を押して着いた返事が光っている所 |
| `14g-direct-quote-translate.png` | すぐ上が別の返事で、翻訳の操作のある返事に乗せた所（ボタンが操作を隠さない） |
| `14h-direct-quote-en.png` | 順番待ちの英語 |
| `14i-direct-quote-below-user.png` | すぐ上が人の発言の返事に乗せた所 |
| `14j-direct-quote-user.png` | 引用の付いた人の発言に乗せた所 |
| `15a-part-quote.png` | 一部だけの引用: 投稿の中の字を選んだところ・「一部」の付いた箱・入力欄の札。15a〜15g は `cargo test screenshots_part_quote -- --ignored`。どれも英語の `-en` がある |
| `15b-part-quote-menu.png` | 選んだ字の上の右クリックのメニュー（「選択した部分を引用して返信」） |
| `15c-part-quote-lost.png` | 元が直されて、引用した所が無くなったとき |
| `15d-part-quote-thread-1100.png`・`15e-part-quote-lost-1100.png` | 幅 1100 のウィンドウの、狭いスレッドの列（15e は引用した所が無くなったとき） |
| `15f-part-quote-narrow.png` | 幅 260 の列（スレッドを開いたチャンネルの側） |
| `15g-part-quote-direct.png` | エージェントとの 1 対 1 の会話 |
| `17a-post-files.png` | エージェントが投稿に付けたファイル（画像・動画・Markdown・見つからないファイル）。17a〜17c は `cargo test screenshots_post_files -- --ignored` |
| `17b-post-files-thread.png`・`17c-post-files-thread-en.png` | 同じ投稿を、スレッドの狭い列に出したとき（17c は英語） |

## 撮っていないもの

- ブラウザのページを映した状態（内蔵の Chromium は `.app` の中でしか動かないため）と、ターミナルに文字が出ている状態。
- MCP サーバーからの質問のカード、ブラウザの頼みの帯、HTTP の認証の帯、ウォークスルーの吹き出し、右下のメンションの知らせ、
  保存していない変更のダイアログ。
