# tanacode-ex が独自に提供する MCP

tanacode-ex が自分で立てる MCP サーバーと、そこで出すツールの一覧です。ワークスペースの `.tanacode/mcp.json`・`.mcp.json` に書いてつなぐ外部の MCP サーバー（tanacode-ex が MCP クライアントとして使うもの）は、ここには含めません。それは [architecture.md](architecture.md) の「MCP クライアント」の項にあります。

この文書はコードの定義から書いています。もとになるのは次のファイルです。

- サーバー: `src/provider/mcp_server.rs`
- 渡すツールの組み立て: `src/runtime.rs` の `definitions`
- ツールの定義: `src/tools.rs`、`src/peers.rs`、`src/memo.rs`、`src/channel_memo.rs`、`src/question.rs`、`src/report.rs`、`src/terminal.rs`、`src/browser.rs`、`src/background.rs`、`src/walkthrough.rs`、`src/scheduled.rs`、`src/status.rs`、`src/workflow.rs`、`src/config_tools.rs`、`src/master_ask.rs`、`src/web_fetch.rs`、`src/skills.rs`、`src/lsp.rs`、`src/mcp_tools.rs`、`src/mcp.rs`
- 確認の要否: `src/permission.rs` の `PermissionEngine::decide` と、`src/runtime.rs` の各ツールの実行

## MCP サーバーは 1 つ: `tanacode`

| 項目 | 内容 |
|---|---|
| サーバー名 | `tanacode`（`SERVER_NAME`。アプリ名の tanacode-ex ではありません） |
| `serverInfo` | `name: "tanacode-ex"`、`version` は Cargo のパッケージのバージョン |
| モデルから見える名前 | `mcp__tanacode__<ツール名>`（例: `mcp__tanacode__read_workspace_file`） |
| つなぎ方 | Streamable HTTP。`127.0.0.1` の空いているポートの `/mcp` に POST。応答は JSON、`tools/call` だけ SSE |
| 認証 | 起動のたびに作る合言葉（Bearer トークン）。合言葉の無い依頼は 401、`Origin` の付いた依頼（ブラウザーから）は 403 |
| 応える method | `initialize`、`ping`、`tools/list`、`tools/call`。ほかは `Method not found`（resources や prompts は出しません）。GET（サーバーからの通知用）は用意していません |
| MCP のバージョン | `2025-06-18`、`2025-11-25`、`2025-03-26`、`2024-11-05`。相手が求めたバージョンがこの中に無ければ `2025-06-18` で応えます |
| 動いている間 | CLI が動いている間だけ。立ち上げたままの CLI（親の会話）では閉じるまで動き、ツールの呼び出しは依頼の間だけ Runtime に渡します。子エージェントなど 1 回で終わる CLI では、依頼が終わると止まります |

### 使う接続

自分でエージェントのループを回す接続（`ProviderKind::uses_cli` が真のもの）だけが、このサーバーを使います。

- **Claude Code**: CLI を起こすたびに一時フォルダー（自分だけが読める）に `mcp.json` を書き、`--strict-mcp-config --mcp-config` でこのサーバーだけをつなぎます。`--allowedTools "mcp__tanacode__*"`（Web 検索を許すエージェントでは `WebSearch` も）で、CLI 側では確認なしに通します。CLI の組み込みのツールの確認を受ける口（`/hook` と、モデルには見せない `approve_cli_mcp_tool`）も出します（[architecture.md](architecture.md) の「CLI の組み込みのツール」）。接続で「Claude Code に登録した MCP サーバーも使う」を入れたときは `--strict-mcp-config` を外し、CLI の側の MCP のツールも同じ口で確認します。
- **Codex**: `mcp_servers.tanacode.url`・`bearer_token_env_var`・`default_tools_approval_mode = "approve"`・`required = true` を、`thread/start`・`thread/resume` の設定（app-server を使えないバージョンでは `-c`）で渡します。

### CLI の組み込みに任せるツール

Claude Code と Codex には、CLI の組み込みと役目の重なるツールを渡しません。どの CLI でも決まりは同じで、選ぶ設定はありません。

| このサーバーのツール | Claude Code の組み込み | Codex の組み込み |
|---|---|---|
| `list_workspace_files`・`find_workspace_files` | `Glob`（一覧は `Bash` も） | コマンド |
| `search_workspace` | `Grep` | コマンド |
| `read_workspace_file` | `Read` | コマンド（画像・PDF・ノートブックは、名前を変えた `view_media_file` を渡す） |
| `write_workspace_file`・`edit_workspace_file` | `Write`・`Edit` | `apply_patch` |
| `notebook_edit` | `NotebookEdit` | なし（このサーバーのツールを渡す） |
| `run_command` | `Bash` | コマンド |

コマンドを裏で動かす分（`run_in_background`）だけは、どちらの CLI にも `run_background_command` の名前で渡します（終わりの知らせと `monitor` のため）。人格の定義などで使わせないツールは、組み込みも渡しません。確認を回せない Codex には、これまでどおり全部を渡します。

OpenAI・Gemini・Ollama・OpenAI 互換 API の接続は、同じツールの定義を API の tools としてそのまま受け取り、この MCP サーバーは通しません。

### 呼び出しの流れと確認

サーバーはツールを実行しません。`tools/call` を Runtime に渡し、ほかの接続と同じ `run_tool` で、引数の確認・許可の判定（利用者に聞くのは、判定が決めきれないときなど）・実行を行います。確認を待つ間や長いコマンドの間は、20 秒ごとに `notifications/progress` を送り（相手が `progressToken` を付けたとき）、15 秒ごとに SSE の keep-alive を送ります。結果に画像（スクリーンショットなど）があれば `image` の content として添えます。

`list_workspace_files`・`read_workspace_file`・`find_workspace_files`・`search_workspace`・`web_fetch` には `annotations.readOnlyHint: true` を付けます。どのツールにも `_meta["anthropic/maxResultSizeChars"] = 200000` を付けます。

## どのツールが並ぶか

`tools/list` に並ぶのは、そのエージェントに渡すツールの定義（`runtime::definitions`）そのものです。エージェントや状態によって変わります。

- **親**（利用者の依頼を直接受けたエージェント）は、下の表のすべての群を、条件に合えば受け取ります。**子エージェント**（`delegate_task` やワークフローで動くもの）は「ワークスペース」（`delegate_task` は無し）・「スキルと言語サーバー」・「MCP」（設定を変える 5 つは無し）の群だけです。
- 人格の定義で使えるツールを決めていれば（`ToolPolicy`）、それに合わないものは外します。ただしチャンネルの群・チャンネルマスターの群・アプリの設定の群（`get_app_update`・`restart_app` を除く）・ほかのエージェントを読む群・メモの群・チャンネルのメモの群は、いつも使えます。
- 最適化圧縮の引き継ぎの間は、メモとチャンネルのメモの群だけになります。
- 内蔵ブラウザ・ターミナル・ウォークスルーの群は、設定の「権限」の「エージェントが使えるツール」で外せます（`src/tool_groups.rs`。tanacode の「MCP の設定」のサーバーごとの入り・切りにあたる）。外した群は、ツールの定義もシステムプロンプトの説明も渡さず、呼ばれても断ります。アプリ全体で 1 つの設定で、次の依頼から効きます。
- ワークスペースの外部 MCP サーバーのツール（`mcp__<サーバー>__<ツール>`）も同じ一覧に並ぶので、Claude Code・Codex からは `mcp__tanacode__mcp__<サーバー>__<ツール>` として見えます。実行は外部 MCP のツールとして、毎回判定に回し、判定が許せば利用者に聞かずに動きます（「このセッションでは確認しない」と「常に許可」はツールごとで、選んだ物は判定もしません）。

| 群 | 渡す条件 |
|---|---|
| ワークスペース | いつも（`delegate_task` は、親で、ほかに使える接続があるときだけ） |
| スキルと言語サーバー | `use_skill` は、使えるスキルがあるとき。`lsp` は、入れたプラグインに言語サーバーがあるとき |
| MCP | 探す・一覧・続きを読むツールは、いつも。設定を変えるツールは、親で、チャンネルマスターか、チャンネルの外の 1 対 1 のエージェントのとき。resources のツールは、resources を出すサーバーがあるとき |
| チャンネル | 親 |
| ほかのエージェントを読む | 親 |
| チャンネルマスター | 親で、チャンネルマスターのとき |
| アプリの設定 | 親で、チャンネルマスターのとき |
| メモ | 親で、メモの置き場があるとき |
| チャンネルのメモ | 親で、チャンネルにいるとき |
| 質問・報告・ファイル | 親 |
| ターミナル | 親で、ターミナルが使えるとき |
| 内蔵ブラウザ | 親で、内蔵ブラウザが使えるとき |
| 裏のコマンド | 親で、裏のコマンドが使えるとき |
| ウォークスルー | 親で、ウォークスルーが使えるとき |
| 予約 | 親で、予約が使えるとき |
| ステータス | 親で、人のステータスがあるとき |
| ワークフロー | 親で、ワークフローの置き場があるとき |

下の表の「確認」は、確認が必要かどうかを示します。どのエージェントも auto で動き（権限のモードとプランモードはありません）、確認が必要なものは、1 段目の表（`src/delegation.rs`）で明らかに安全なら聞かずに通し、ほかはチャンネルのメンバーならチャンネルマスターが、ほかのエージェントなら判定役が答え、決めきれない物を人に聞きます（[architecture.md](architecture.md) の「チャンネルマスターが確認に答える」）。「毎回」は「このセッションでは確認しない」を選べず、毎回確かめます。ただし、設定の「確認せずに許可するツール」に入れたターミナル（`type_in_terminal`）・内蔵ブラウザの確認・PR へのコメント（`post_walkthrough`）は、「毎回」でも判定せずに通します。引数の `*` は必須です。

作業フォルダと追加フォルダの外のファイルは、「なし」の読むツールでも、大事な場所（`~/.ssh`・資格情報・`.env` など）とネットワークの場所なら判定に回します。外に書くときは、いつも判定に回します。

## ワークスペース

| ツール | すること | 主な引数 | 確認 |
|---|---|---|---|
| `list_workspace_files` | フォルダの直下のファイルとフォルダを並べる（読むだけ） | `path*` | なし |
| `read_workspace_file` | ファイルを読む。テキストは既定で 2000 行まで。画像は結果に添える（大きな画像は縮めて）。PDF は選んだページの文字を返し（1 回に 20 ページまで）、選んだページだけの PDF（Gemini・OpenAI）か、ページの画像（ほかの接続。この MCP サーバーでは `image`。1 回に 5 ページまで）を添える。ノートブックはセルと出力を返し、画像の出力も添える | `path*`、`offset`、`limit`、`pages` | なし |
| `find_workspace_files` | glob でファイルを探す。`.gitignore` のものは除く | `pattern*`、`path` | なし |
| `search_workspace` | 正規表現で中身を検索し、`path:line: text` で返す | `pattern*`、`path`、`glob`、`case_insensitive` | なし |
| `write_workspace_file` | ファイルを作る、または中身を丸ごと置き換える | `path*`、`content*` | あり（作業フォルダ・追加フォルダの中で機微なパスでなければ表で通す。「このセッションでは確認しない」は選べない） |
| `edit_workspace_file` | ファイルの中の文字列をそのまま置き換える | `path*`、`old_string*`、`new_string*`、`replace_all` | あり（同上） |
| `notebook_edit` | ノートブック（`.ipynb`）のセルを置き換える・足す・消す。Jupyter と同じ形（字下げ 1）で書く | `path*`、`cell_id`、`new_source`、`cell_type`、`edit_mode` | あり（編集と同じ。確認にはセルの前後の中身を出す） |
| `run_command` | ワークスペースでシェルのコマンドを実行する。既定 120 秒、最大 600 秒 | `command*`、`description`、`timeout_seconds`、`run_in_background` | あり（このセッションで同じコマンドを許していればなし） |
| `web_fetch` | URL のページを読む。HTML は Markdown にし、長いページは区切って返す。別のホストへの転送と、https から http へ下がる転送は追わずに転送先を返す | `url*`、`offset`、`max_chars` | この Mac の外の先はあり（許す単位はホスト名だけ。利用者が同じホストを「このセッションでは確認しない」にしているか、使っているスキルの `allowed-tools` に当たればなし） |
| `delegate_task` | 別の接続とモデルの子エージェントに仕事を任せる | `connectionId*`、`model*`、`task*` | 毎回 |

## スキルと言語サーバー

| ツール | すること | 主な引数 | 確認 |
|---|---|---|---|
| `use_skill` | スキルの本文を、引数を埋めて読み込む。`file` を渡すと、スキルに付いたファイルを読む | `skill*`、`args`、`file` | `allowed-tools`・`disallowed-tools`・`hooks` を持つスキルはあり（このセッションで同じスキルを許していればなし）。本文に埋め込まれたコマンドは、`run_command` と同じ |
| `lsp` | 入れたプラグインの言語サーバーで、定義・参照・型・シンボルなどを調べる（読むだけ） | `operation*`、`path*`、`line`、`character`、`query` | リポジトリが入れたプラグインの言語サーバーを初めて起こすときと、起こす物が変わったときはあり。ほかはなし |

## MCP

外部の MCP サーバーを探す・設定する・使うためのツールです（`src/mcp_tools.rs`・`src/mcp.rs`）。キーは引数で受け取らず、`${secret:名前}` の形の参照だけを書かせます。

| ツール | すること | 主な引数 | 確認 |
|---|---|---|---|
| `mcp_find_server` | つなぐ MCP サーバーを、内蔵の一覧と公式の MCP Registry から探す | `query*` | なし |
| `mcp_list_servers` | 設定にある MCP サーバーと、その状態を並べる（キーの値は出さない） | なし | なし |
| `mcp_read_output` | 長すぎてファイルに置いた MCP のツールの結果の、続きを読む | `path*`、`offset` | なし |
| `mcp_add_server` | MCP サーバーを設定に足し、その場でつなぐ | `name*`、`catalog_id`、`url`、`type`、`headers`、`command`、`args`、`env`、`origin`、`origin_url`、`oauth_client_id`、`place` | 毎回（内蔵の一覧どおりに足すときだけ判定に回り、ほかは必ず人に聞く） |
| `mcp_update_server` | 設定にある MCP サーバーを直し、つなぎ直す（`.mcp.json` の物は不可） | `mcp_add_server` と同じ（`place` は無し） | 毎回（必ず人に聞く） |
| `mcp_remove_server` | MCP サーバーを設定から消して止める（`.mcp.json` の物は不可） | `name*`、`forget_credentials` | 毎回（必ず人に聞く） |
| `mcp_request_login` | OAuth のログインを待っているサーバーの、ログインのカードをもう一度出す | `name*` | なし |
| `mcp_request_secret` | キーが足りないサーバーの、キーの入力のカードを出す | `name*` | なし |
| `mcp_list_resources` | MCP サーバーの resources を並べる | `server` | なし |
| `mcp_read_resource` | MCP サーバーの resource を読む | `server*`、`uri*` | あり（このセッションで同じサーバーを許していればなし） |

外部の MCP のツールが多いときに、使う物を探して読み込む `mcp_search_tools`（`query*`、`max_results`。確認なし）は、OpenAI・Gemini・Ollama・OpenAI 互換 API の接続にだけ渡し、この MCP サーバーには並びません。

## チャンネル

| ツール | すること | 主な引数 | 確認 |
|---|---|---|---|
| `post_message` | チャンネルかスレッドに投稿する。`@名前` でメンション | `channel*`、`text*`、`thread`、`quote`、`images`、`files` | なし |
| `add_reaction` | 投稿にスタンプを付ける（`remove` で外す）。使えるスタンプは説明に並べる（既読の「見ました」はアプリが自動で付けるので並べない） | `channel*`、`post*`、`stamp*`、`remove` | なし |
| `edit_message` | 自分の投稿を直す | `channel*`、`post*`、`text*` | なし |
| `delete_message` | 自分の投稿を消す | `channel*`、`post*` | なし |
| `search_posts` | 入っているチャンネルの投稿を語で探す | `query*`、`channel`、`limit` | なし |
| `read_channel` | チャンネル直下の最近の投稿を新しい順に読む（スレッドの名前があれば添える） | `channel*`、`limit`、`before` | なし |
| `read_thread` | スレッドの投稿をすべて読む（名前があれば添える） | `channel*`、`thread*` | なし |
| `name_thread` | スレッドに名前を付ける・変更する。空の文字列で削除する。人が付けた名前は変更も削除もできない | `channel*`、`thread*`、`name*` | なし |
| `list_members` | チャンネルのメンバー（エージェントと利用者）を並べる | `channel*` | なし |
| `my_mentions` | 自分へのメンションを新しい順に並べる | `limit` | なし |

`files` で付けたファイルは、種類と大きさを問わずパスだけを投稿に持たせます（10 件まで。無いファイルとフォルダがあれば投稿しない）。メンションした相手にもパスだけを伝え、読むときの許可は通常のファイルと同じです。

`name_thread` は、参加しているチャンネルのスレッドに使えます。エージェントが付けた名前は、同じチャンネルのほかのエージェントも変更・削除できます。人が付けた名前を変更しようとすると、今の名前と理由を返します。名前の決まり（1 行・80 字まで）は、人が付けるときと同じです。

メンションで届く投稿に画像が添えてあれば（エージェントが `images` で添えたものも、人が入力欄で添えたものも）、その依頼の間だけ画像をモデルに見せ、依頼の文に「画像が n 枚添えられています」と書き足します。人が添えたほかのファイル（大きな画像も）は、写しの絶対パス・名前・種類・大きさを依頼の文に書き足し、`read_workspace_file` で確認なしに読めます（そのエージェントが見られる添付だけ。ほかの添付は判定に回ります）。接続の 1 回の頼みに入りきらない画像も、同じくファイルとして場所を渡します。人が予約した投稿も、時刻が来たら人の投稿として同じように届きます。

## ほかのエージェントを読む

| ツール | すること | 主な引数 | 確認 |
|---|---|---|---|
| `read_agent` | チャンネルを共にするエージェントの状態と最近の会話を読む | `agent*`、`turns`、`max_response_chars` | なし |
| `get_agent_diff` | ほかのエージェントのフォルダの変更（ブランチの差分）を読む | `agent*`、`path` | なし |

## チャンネルマスター

| ツール | すること | 主な引数 | 確認 |
|---|---|---|---|
| `create_agent` | エージェントを作ってチャンネルに入れる（git なら専用の worktree とブランチ） | `name`、`persona`、`template` | なし |
| `archive_agent` | 不要になったエージェントをアーカイブする | `name*` | なし |
| `answer_member_permission` | メンバーの確認に、利用者の代わりに答える（許す・断る）。自分の操作の確認にも答える | `id*`、`decision*`、`reason*` | なし |
| `read_member_permission` | 1 つの依頼に入らない長い確認の全文を、分けて読む。全部を読むまで許せない | `id*`、`part*` | なし |
| `answer_member_question` | メンバーの質問に、利用者の代わりに答える（答える・利用者に回す） | `id*`、`decision*`、`reason*`、`answers` | なし |

## アプリの設定

チャンネルマスターに、tanacode-ex そのものの設定を読んだり変えたりさせるツールです（`src/config_tools.rs`）。利用者が「Codex もつないで」「レビュー用のエージェント定義を作って」のように頼んだときに使います。

- 読む 4 つは確認なしで答えます。秘密（API キーなど）はどこにも出しません。接続は「キーあり」「ログイン済み」などの状態だけを返します。
- 変える 9 つ（`restart_app` も）は、まず画面が中身を確かめて「何をどう変えるか」の文（項目ごとに前 → 後）を作り、その文を毎回、判定役に回します（`PermissionDetail::Setting`）。**判定役が許せば、利用者に聞かずに変えます。** 判定役が決めきれないときなどは、確認のカード（チャンネルで頼まれた作業なら、きっかけの投稿のスレッドに出ます）で利用者に見せ、許されたら、同じ引数での呼び直しで 1 回だけ変えます。確認のあとに設定が変わって文が違えば、変えずに断ります。「このセッションでは確認しない」は選べません。
- 秘密は受け取りません。引数の名前に key・token・password・secret・credential を含むものは、値を返さずに断ります。`add_connection` は接続の枠を作るだけで、作ると設定画面の「接続」を開き、利用者がそこで API キーを入れる（キーチェーンに保存）か、CLI のログインのボタンでログインします。
- 変えないもの: 確認なしで通すツール（「常に許可」）、遠隔操作、1Password のリンク、CLI の場所、自分の名前とアイコン、自作のスタンプ。エージェント自身の確認の重さや外からの入り口に関わるか、利用者の持ち物なので、`get_app_settings` で読むだけにして、利用者が設定の画面で変えます。

| ツール | すること | 主な引数 | 確認 |
|---|---|---|---|
| `list_templates` | エージェント定義（ツールの名前では template）を並べる。`name` でその指示を全文読む | `name` | なし |
| `list_connections` | 接続（名前・ID・種類・設定フォルダ・準備できているか・モデルの一覧）と既定を並べる | なし | なし |
| `get_app_settings` | アプリ全体の設定（変えられるものと、読むだけのもの）を返す | なし | なし |
| `get_app_update` | アプリのバージョンと、新しいバージョンを入れられるかを返す | なし | なし |
| `create_template` | エージェント定義を作る | `name*`、`instructions`、`persona`、`connection`、`model`、`context_size`、`web_search`、`image_generation` | 毎回 |
| `update_template` | エージェント定義を直す（作ったエージェントは変わらない） | `name*`、`new_name`、ほかは `create_template` と同じ | 毎回 |
| `delete_template` | エージェント定義を消す（作ったエージェントは残る） | `name*` | 毎回 |
| `add_connection` | 接続の枠を足し、設定画面を開く。同じ設定フォルダの Claude Code と、2 つ目の Codex は断る | `kind*`、`name`、`base_url`、`claude_dir` | 毎回 |
| `update_connection` | 接続の名前・接続先・設定フォルダを直す | `connection*`、`name`、`base_url`、`claude_dir` | 毎回 |
| `remove_connection` | 接続を消す（キーも消え、使っていたエージェントは既定に戻る）。その接続で作業中のメンバーがいれば断る | `connection*` | 毎回 |
| `update_app_settings` | 既定の接続・モデル・エフォート、自動の最適化圧縮、コンテキストの上限、通知、言語を変える | `default_connection`、`default_model`、`default_effort`、`auto_compact`、`context_window`、`notifications`、`language` | 毎回 |
| `configure_agent` | 自分のチャンネルのエージェントの接続とモデル・コンテキストの大きさ・各社の側のツールを変える（作業中のエージェントと自分は断る） | `name*`、`connection`、`model`、`context_size`、`web_search`、`image_generation` | 毎回 |
| `restart_app` | 作業中のエージェントを区切りで止めて、アプリを起動し直す。新しいバージョンがあれば入れ替える | なし | 毎回 |

`connection` は接続の名前・ID・種類（その種類が 1 つだけのとき）で指定し、`default` で既定に従います。モデルは、接続のモデルの一覧が読めていればその中から選ばせます。`context_size`・`context_window` は 1000 以上のトークン数か、0 で自動に戻します。

## メモ

| ツール | すること | 主な引数 | 確認 |
|---|---|---|---|
| `memo_overview` | メモの全リストと、開いているカードを返す | なし | なし |
| `memo_read` | カードを全文で読む | `list*`、`numbers*` | なし |
| `memo_add` | リストにカードを足す（無ければリストを作る） | `list*`、`cards*`、`kind`、`description` | なし |
| `memo_update` | カードの題か本文を書き直す | `list*`、`number*`、`title`、`body` | なし |
| `memo_check` | todo のカードにチェックを付ける・外す | `list*`、`numbers*`、`done`、`note` | なし |
| `memo_close` | カードを閉じる（決めごとは取り消しか決着） | `list*`、`numbers*`、`as`、`reason` | なし |
| `memo_list` | リストの名前・説明を変える、消す | `list*`、`name`、`description`、`delete` | なし |

## チャンネルのメモ

チャンネルにいるエージェントなら誰でも使えます（チャンネルマスターに限りません）。右ペインの「概要」のタブに出します。

| ツール | すること | 主な引数 | 確認 |
|---|---|---|---|
| `channel_memo_read` | チャンネルのメモ全体（目的・覚えておくこと・進み具合・残り・あなたに頼むこと）を返す | `section`、`numbers`、`closed` | なし |
| `channel_memo_add` | カードを足す（覚えておくことは足すか閉じるだけ） | `section*`、`cards*` | なし |
| `channel_memo_update` | カードの題・本文・担当・スレッドを書き直す（覚えておくことと進み具合は不可） | `section*`、`number*`、`title`、`body`、`assignee`、`thread` | なし |
| `channel_memo_check` | 残り・あなたに頼むことにチェックを付ける・外す | `section*`、`numbers*`、`done`、`note` | なし |
| `channel_memo_close` | カードを閉じる（覚えておくことは取り下げか決着と理由が必要） | `section*`、`numbers*`、`as`、`reason` | なし |
| `channel_memo_progress` | 自分の進み具合のカードを書く（1 エージェント 1 枚、`done` で外す） | `title`、`body`、`thread`、`done` | なし |

## 質問・報告・ファイル

| ツール | すること | 主な引数 | 確認 |
|---|---|---|---|
| `ask_user_question` | 利用者に選択肢つきの質問を 1〜4 個出す。答えはあとで届く | `questions*` | なし |
| `send_file` | ファイルを利用者に渡す（会話にカードで出す。写しは作らない） | `files*`、`caption` | なし |

## ターミナル

| ツール | すること | 主な引数 | 確認 |
|---|---|---|---|
| `list_terminals` | チャンネルのターミナル（利用者が開いた物も。チャンネルの外なら、そのエージェントの物）を並べる | なし | なし |
| `read_terminal` | ターミナルの最後の行を読む | `id*`、`lines` | なし |
| `type_in_terminal` | ターミナルに打ち込む（`new_tab` で新しいタブ） | `id`、`text`、`key`、`enter`、`new_tab` | 毎回 |

## 内蔵ブラウザ

| ツール | すること | 主な引数 | 確認 |
|---|---|---|---|
| `browser_navigate` | URL を開く | `url*`、`new_tab` | 次の先はなし: この Mac の中（localhost など）・`*.local`・設定で足した先・1Password のアイテムを控えたサイト・そのタブで利用者がアドレス欄から開いた先と一度許された先（`new_tab` で開くときは、このタブの分は効かない）。ほかは毎回 |
| `browser_get_text` | ページのタイトル・URL・見えている文字を読む | `selector` | なし |
| `browser_screenshot` | スクリーンショットを撮って結果に添える | `selector`、`fullPage`、`save` | なし |
| `browser_get_accessibility_tree` | アクセシビリティツリーを読む | なし | なし |
| `browser_inspect` | 要素の HTML・位置・計算されたスタイルを読む | `selector*`、`properties` | なし |
| `browser_get_console_logs` | コンソールの出力を読む | `level`、`clear` | なし |
| `browser_get_failed_requests` | 失敗した通信を読む | `clear` | なし |
| `browser_evaluate` | ページで JavaScript を実行する | `expression*` | localhost 以外のページでは毎回 |
| `browser_list_tabs` | 自分のタブを並べる | なし | なし |
| `browser_select_tab` | 番号のタブを今のタブにする | `index*` | なし |
| `browser_close_tab` | タブを閉じる | `index` | なし |
| `browser_click` | 要素（か座標）を押す | `selector`、`x`、`y`、`button`、`double`、`modifiers` | なし |
| `browser_hover` | 要素（か座標）にポインタを置く | `selector`、`x`、`y` | なし |
| `browser_drag` | ドラッグする | `selector`・`x`・`y`、`toSelector`・`toX`・`toY`・`deltaX`・`deltaY` など | なし |
| `browser_type` | 文字を打つ | `text*`、`selector`、`clear`、`submit` | なし |
| `browser_press_key` | キーを押す | `key*`、`modifiers` | なし |
| `browser_scroll` | スクロールする | `selector`、`deltaX`、`deltaY` | なし |
| `browser_wait_for` | 要素か文字が出る（消える）まで待つ | `selector`、`text`、`state`、`timeoutMs` | なし |
| `browser_set_viewport` | ページの大きさや機種を変える | `device`、`width`、`height`、`deviceScaleFactor`、`mobile` | なし |
| `browser_touch` | 指でのタップ・長押し・スワイプ・ピンチ | `action*`、`selector`、`x`、`y` など | なし |
| `browser_throttle` | CPU か回線を遅くする | `cpu`、`network` | なし |
| `browser_handle_dialog` | alert・confirm・prompt・離れる確認に答える | `accept*`、`promptText` | localhost 以外のページを離れる確認に OK するときは毎回 |
| `browser_get_downloads` | ダウンロードしたファイルを並べる | なし | なし |
| `browser_upload_file` | Mac のファイルを file の input に添える | `paths*`、`selector`、`x`、`y` | localhost 以外のページでは毎回 |
| `browser_fill_credential` | 1Password のアイテムの値を、モデルに見せずにログインの欄へ入れる | `item`、`fields`、`usernameSelector`、`passwordSelector`、`oneTimePasswordSelector` | なし |
| `browser_ask_user_to_act` | 自分ではできないこと（ログインなど）を利用者に頼む | `message*` | なし |

## 裏のコマンド

| ツール | すること | 主な引数 | 確認 |
|---|---|---|---|
| `background_output` | `run_command` の `run_in_background` か `monitor` で始めたコマンドの出力と状態を読む。`id` を省くと一覧 | `id`、`lines` | なし |
| `stop_background` | 裏のコマンドを止める | `id*` | なし |
| `monitor` | コマンドを裏で動かし、出した行を知らせとして受け取る。既定 5 分、最大 30 分（`persistent` なら止めるまで） | `command*`、`description*`、`timeout_ms`、`persistent` | あり（`run_command` と同じ） |

## ウォークスルー

| ツール | すること | 主な引数 | 確認 |
|---|---|---|---|
| `start_walkthrough` | 手順を渡してウォークスルーを始め、エディタで最初の手順を開く | `title*`、`steps*` | なし |
| `show_code` | 手順の外の場所をエディタで見せる | `path*`、`start_line*`、`body*`、`end_line`、`view` | なし |
| `post_walkthrough` | ウォークスルーを今のブランチの PR にコメントとして載せる | `repost` | 毎回 |
| `walkthrough_status` | 手順と、利用者が今見ている手順を返す | なし | なし |

## 予約

| ツール | すること | 主な引数 | 確認 |
|---|---|---|---|
| `schedule_wakeup` | 決めた時刻に自分へメッセージを送る予約をする | `message*`、`at`、`in_minutes`、`even_if_scheduled` | なし |
| `list_wakeups` | 自分への予約（自分と利用者が入れたもの）を並べる | なし | なし |
| `cancel_wakeup` | 自分が入れた予約を取り消す | `id*` | なし |

## ステータス

| ツール | すること | 主な引数 | 確認 |
|---|---|---|---|
| `set_user_status` | 利用者に頼まれたときに、利用者のステータス（busy・away など）を変える | `status*`、`minutes` | なし |

## ワークフロー

| ツール | すること | 主な引数 | 確認 |
|---|---|---|---|
| `run_workflow` | ワークフローのスクリプトを動かし、`agent()` ごとに子エージェントを走らせる | `script`、`script_path`、`name`、`args`、`resume_from_run_id` | 毎回 |
| `get_workflow` | ワークフローの実行の状態を返す。`run_id` を省くと一覧 | `run_id`、`max_result_chars` | なし |

`run_workflow` の確認には、スクリプトに続けて `args` と `workflow()` で呼ぶスクリプトの中身も表示します。中身を確認の前に読み込むため、名前は `workflow('review')` のように文字列で直接書きます。変数や式で渡した名前は実行されず、エラーになります。表示する内容が 6 万文字を超えるときは AI の判定に回さず、ユーザーの確認カードに出します。

## MCP を通さないもの

`web_search`（Web 検索）は Tool Registry のツールではなく、各社の内蔵のものを使います。Claude Code では `--tools` の `WebSearch`、Codex では `web_search` の設定で、エージェントの設定に合わせて切ります。この MCP サーバーには並びません。各社の検索を持たない接続（Ollama・OpenAI 互換・Gemini 3 より前のモデル・OpenAI で Web 検索を断ったモデル）だけは、同じ名前の共通のツール（`query*`、`allowed_domains`、`blocked_domains`。確認なし。見えない CEF のページで Google の結果のページを読む。`src/web_search.rs`）を API の tools として渡します。
