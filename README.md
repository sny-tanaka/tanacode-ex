<p align="center"><img src="assets/logo-text.png" alt="tanacode-ex" width="420"></p>

<h1 align="center">さらばAI疲れ</h1>

<p align="center">
  AI の長い出力を追いかけなくていい。<br>
  依頼はスレッドで。エージェント同士で作業を進め、あなたには報告が届きます。<br>
  AI のチームとチャンネルで働く macOS アプリです。
</p>

<p align="center"><b>日本語</b> ・ <a href="README.en.md">English</a></p>

<p align="center">
  <img src="assets/readme/channel-ja.png" width="100%" alt="「ショップサイト」のチャンネルに、依頼が 3 件並び、それぞれに返信の件数が表示されている。右側に開いたスレッドでは、@lead・@coder・@reviewer がメンションで依頼し合いながら作業を進め、最後に「終わりました」と報告が届いている">
</p>

## できること

- **途中の出力を追わなくていい** — チャンネルに表示されるのは、エージェントの投稿とあなたへの質問や確認だけ。作業中の出力は流れません。詳しい内容は、エージェントを開けばいつでも確認できます。
- **話が混ざらない** — チャンネルはプロダクトやチームごと。依頼は Slack のように 1 件ずつスレッドで進められます。
- **エージェント同士で進む** — メンションで作業やレビューを依頼し合えます。まとめ役のチャンネルマスターは、作業を割り振り、メンバーの確認にも回答します。
- **好きな AI を組み合わせられる** — Claude Code・Codex・Antigravity・OpenAI・Gemini・Ollama・OpenAI 互換 API をエージェントごとに選べます。
- **その場で確認でき、外出先からも依頼できる** — エディタ・差分・ターミナル・ブラウザがチャンネルの隣にあります。自分のスマホからも依頼を送り、報告を受け取れます。

## インストール

Apple silicon の Mac と macOS 13 以降が必要です。

```sh
brew install --cask sny-tanaka/tanacode/tanacode-ex
```

zip やソースからインストールする方法は、使い方の[「インストール方法」](docs/guide.md#インストール方法)にあります。

## はじめる

1. アプリを開き、使う AI を 1 つ以上接続する
2. プロダクトやチームの単位でチャンネルを作り、作業フォルダとエージェントを決める
3. `@名前` を付けて依頼を 1 件投稿する。続きはその投稿のスレッドで

詳しくは[使い方](docs/guide.md)を確認してください。

## 使う前に

- **非公式のアプリです。** 個人が開発しているもので、Anthropic・OpenAI・Google・Slack などとは関係がなく、承認も後援も受けていません。
- **エージェントは多くの操作をあなたに確認せずに進めます。** 許可するかどうかはルールと AI が判定しますが、判定が誤ることも、判定の対象にならない操作もあります。コマンドはサンドボックスなしで、あなたの権限で実行されます。[詳しく](docs/privacy-and-safety.md#エージェントの操作の判定)
- **会話とエージェントが読んだファイルの内容は、接続した AI の提供元に送信されます。** 作業フォルダの `.env` なども確認なしで読むことがあります。作者のサーバーはありません。[詳しく](docs/privacy-and-safety.md#外部に送信するデータ)
- **料金と利用条件は、各社とあなたの契約に従います。** Claude Code・Codex・Antigravity は、自分でインストールしてログインしたものを使います。[詳しく](docs/guide.md#接続)

## 関連ドキュメント

[使い方](docs/guide.md) ・ [安全とプライバシー](docs/privacy-and-safety.md) ・ [脆弱性の報告](SECURITY.md) ・ [設計](docs/architecture.md)

不具合と要望は [Issues](https://github.com/sny-tanaka/tanacode-ex/issues) へ。開発に参加する場合は [CONTRIBUTING.md](CONTRIBUTING.md) を確認してください。

ライセンスは [MIT](LICENSE) です。同梱している第三者のソフトウェアとフォントには、それぞれのライセンスが適用されます。会社名と製品名は、それぞれの所有者の商標です。
