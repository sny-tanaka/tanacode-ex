# 置き換えの表

前からある部品を、どの新しい部品にするか。

## ボタン

| 今 | 新しい部品 | 変わる所 |
|---|---|---|
| アイコンだけ `Small`（20・角丸 4） | IconButton 小・控えめ | 20 → 24（`r-xs`・アイコン 14） |
| アイコンだけ `Ghost`（26・角丸 6） | IconButton 中・控えめ | 26 → 32 |
| アイコンだけ `Boxed`（24・枠付き） | IconButton 中・枠付き | 24 → 32（欄の高さにそろえる） |
| アイコンだけ `Primary`（30・送信） | IconButton 大・主 | 30 → 36、角丸 7 → 6 |
| アイコンだけ `Danger`（30・中断） | IconButton 大・中断 | 30 → 36、ふだんから `DANGER_TINT` の地 |
| `text_button` `Normal` | Button 中・ふつう | 文字 12.5 → 13、内側 左 8 右 12 |
| `text_button` `Primary`（紫で塗る） | Button 中・主 | 塗りをやめて `SEND_*`（送信と同じ） |
| `text_button` `Danger` | Button 中・危ない | ふだんから `DANGER_TINT` の地と `DANGER` の文字 |
| `card_button`（文字だけ） | Button 中（主・ふつう・控えめ） | 必ずアイコンを付ける |
| `activity_button`（44×42） | ActivityBar のボタン | 44×40、選択の印を 2 種類に |
| `corner_button`（28） | IconButton 中・控えめ | 28 → 32 |
| `new_agent_button`（34・角丸 8） | Button 大・ふつう（残りの幅いっぱい。右に「既存の会話を開く」のアイコンだけのボタン） | 34 → 36、角丸 8 → 6 |
| 生の egui のボタン（更新・ブランチと PR・予約の候補・メニュー） | Button / ステータスバーの項目 / Popover の中の Button / Menu の行 | 生のボタンを無くす |

## 入力・選択

| 今 | 新しい部品 |
|---|---|
| 1 行の入力欄（egui の既定に色） | TextField 1 行 |
| 複数行（指示・コミットメッセージ） | TextField 複数行 |
| チャットの入力欄（エージェント）と投稿の入力欄（チャンネル・スレッド） | Composer（1 つの型。道具を出し入れ） |
| 検索欄（検索・⌘P・スタンプ・名前で探す） | TextField 検索（トグルは ToggleButton） |
| パスの欄 | TextField パス |
| URL の欄 | TextField URL |
| 数値の欄＋「自動に戻す」 | TextField 数値＋ IconButton 枠付き（Undo） |
| その場の名前（✓ で決める） | TextField その場の名前 |
| ComboBox（項目にアイコンなし）・MCP の生の ComboBox | Select（項目にアイコン） |
| 接続・モデル・エフォートの 3 つのセレクト | ModelPicker |
| `check`（紫で塗る） | Choice チェック |
| 質問の選択肢の ☑☐◉○ | Choice の選択肢の行 |
| エディタのセグメント | Segmented |
| 並べ替えのトグル（大きい順／会話の順） | Segmented（アイコンだけ） |
| 増減（−・人数・＋） | Stepper |
| 在席の「✓」 | Menu の行の選んでいる印（Check `IDE`） |
| スタンプの格子・アバターの格子 | GridPicker |

## 浮く面・ダイアログ

| 今 | 新しい部品 |
|---|---|
| 右クリックのメニュー（`menu_item`・角丸 6） | Menu（面 `r-md` 8、行 `r-sm` 6） |
| ボタンから開くメニュー・入れ子 | Menu（入れ子は ChevronRight） |
| 入力の補完（青の選択） | Suggestions（紫の選択） |
| スタンプ選び・予約の日時 | Popover |
| ツールチップ（egui の既定）・乗せると出る情報 | Tooltip 短い・くわしい |
| `dialog_title`・`DialogFooter` | Dialog の見出しと下の帯 |
| 幅 320・340・380・420・440・520・760 | 360・440・560・760 |
| Window（設定・プロフィール・スタンプ・アーカイブ） | Dialog（全部モーダル） |
| ⌘P（幅 520・見出しなし） | Dialog 一覧の型（560）。見出しなし・検索欄が頭 |

## 一覧・移動・見出し

| 今 | 新しい部品 |
|---|---|
| チャンネルの行（28） | ListRow 1 段 |
| エージェントの行（44） | ListRow 2 段 |
| エージェント定義の行 | ListRow 1 段（アバター 20、乗せると編集の鉛筆） |
| 「＋ エージェントを追加」の行 | ListHeader の右の ＋ |
| 「アーカイブしたチャンネル」の行 | ListRow 1 段（`TEXT_SECONDARY`・右に数） |
| ファイルツリーの行 | ListRow ツリー（28） |
| 設定のナビの行 | ListRow 1 段（選ぶと紫） |
| メンバーの行・コンテキストの行（34）・ソース管理の行 | ListRow 1 段・ゆったり（36） |
| 左の列の見出し（11px 大文字・字間） | ListHeader（13 700・開閉・＋） |
| エディタ・ターミナル・ブラウザのタブ | Tabs（1 つの型） |
| 列の見出し・パネルの見出し・`section_title`・`field_label` | Header の 4 段 |

## 会話・状態

| 今 | 新しい部品 |
|---|---|
| ツールのカード（枠 `BORDER_SUBTLE`） | ToolCard（地 `BG_HOVER`・枠は動いている間だけ） |
| ツールのまとまり | ToolCard のまとまりの 1 行 |
| ワークフロー | ToolCard の中の段階の行 |
| 許可の確認・計画の承認（`WARN` の枠） | AwaitCard（`WARN` の枠のまま、操作をアイコン＋文字に） |
| エージェントからの質問・MCP の質問（`IDE` の枠） | AwaitCard（`WARN` の枠にそろえる） |
| 答えた質問（`BORDER_STRONG`） | Card の「答えたあと」の 1 行 |
| メンションで届いた依頼 | Card（情報） |
| ブラウザの頼み（枠なし） | AwaitCard（会話の中）／ Banner（スレッド・ブラウザ） |
| システムの知らせ（12px の文字だけ） | EventRow |
| 「{name} は投稿せずに作業を終えました」 | EventRow |
| 投稿の行・まとめた続き・削除（斜体）・その場の編集 | Post（削除は斜体をやめる） |
| スタンプのチップ（角丸 12） | Post のチップ（`r-full`） |
| スレッドのまとめの「●」 | Post のスレッドのまとめ（At 14） |
| 人の発言・エージェントの返事・作業中の行・始めの画面 | AgentTurn |
| コードブロックの「▶ 実行」 | Markdown のコードブロックの見出し（Play の控えめのボタン） |
| 点（青・緑・黄） | Indicator の点 |
| タイトルバーの egui のぐるぐる | Indicator のぐるぐる |
| マスターの「M」 | Indicator の王冠の角＋ Post のマスターのタグ |
| 数の印（無い） | Indicator の数の印（新しく作る） |
| コンテキストのゲージ（40×4）・CPU とメモリ（28×4） | Gauge |
| 利用枠の半円のメーター | Gauge の利用枠のカード（枠ごとの輪） |
| 右下の知らせ（幅 300） | Notification（幅 320） |
| ステータスバーの 1 行の知らせ | Toast（新しく作る）。ステータスバーは状態だけ |
| 帯（場所ごとに別の形） | Banner |
| 空の状態（灰色の文 1 行） | EmptyState |
| アバター 14・20・24・36・40・48・56・64 | Avatar 16・20・24・36・48・64 |
