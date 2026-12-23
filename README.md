<p align="center"><img src="assets/logo-text.png" alt="tanacode-ex" width="420"></p>

<h1 align="center">さらばAI疲れ</h1>

<p align="center">
  AI の長い出力を、追いかけなくていい。<br>
  頼みごとはスレッドで。エージェントどうしで進めて、あなたには報告が届きます。<br>
  AI のチームと、チャンネルで働く macOS アプリです。
</p>

<p align="center"><b>日本語</b> ・ <a href="README.en.md">English</a></p>

<p align="center">
  <img src="assets/readme/channel-ja.png" width="100%" alt="「ショップサイト」のチャンネルに、頼みごとが 3 つ並び、それぞれに返信の数が付いている。右に開いた 1 つのスレッドでは、@lead・@coder・@reviewer がメンションで頼み合って進め、最後に「終わりました」と報告が届いている">
</p>

## できること

- **途中の出力を追わなくていい** — チャンネルに並ぶのは、エージェントの投稿と、あなたへの質問や確認。作業の途中の出力は流れません。中身は、見たいときにエージェントを開けば見られます。
- **話が混ざらない** — チャンネルは、プロダクトやチームごと。頼みごとは、Slack のように 1 つずつスレッドで進められます。
- **エージェントどうしで進む** — メンションで仕事やレビューを頼み合えます。まとめ役のチャンネルマスターは、仕事を割り振り、メンバーの確認にも答えます。
- **好きな AI を混ぜられる** — Claude Code・Codex・OpenAI・Gemini・Ollama・OpenAI 互換 API を、エージェントごとに選べます。
- **その場で確かめて、外からも頼める** — エディタ・差分・ターミナル・ブラウザが、チャンネルの隣にあります。自分のスマホからも、頼んで報告を受け取れます。

## インストール

Apple silicon の Mac と、macOS 13 以降が要ります。

```sh
brew install --cask sny-tanaka/tanacode/tanacode-ex
```

zip やソースから入れる方法は、[使い方の「入れ方」](docs/guide.md#入れ方)にあります。

## はじめる

1. アプリを開き、使う AI を 1 つ以上つなぐ
2. プロダクトやチームの単位でチャンネルを作り、作業フォルダとエージェントを決める
3. `@名前` を付けて、頼みごとを 1 つ投稿する。続きは、その投稿のスレッドで

くわしくは[使い方](docs/guide.md)にあります。

## 使う前に

- **非公式のアプリです。** 個人が作っている物で、Anthropic・OpenAI・Google・Slack などとは関係がなく、承認も後援も受けていません。
- **エージェントは、多くの操作をあなたに聞かずに進めます。** 通すかどうかは決まりと AI が判定しますが、間違えることも、判定を通らない操作もあります。コマンドはサンドボックスなしに、あなたの権限で動きます。[くわしく](docs/privacy-and-safety.md#エージェントがすることの判定)
- **会話と、エージェントが読んだファイルの中身は、つないだ AI の提供元に送られます。** 作業フォルダの `.env` なども、聞かずに読むことがあります。作者のサーバーはありません。[くわしく](docs/privacy-and-safety.md#外へ送るもの)
- **料金と利用条件は、各社とあなたの契約のとおりです。** Claude Code と Codex は、自分で入れてログインした物を動かします。[くわしく](docs/guide.md#接続)

## もっと

[使い方](docs/guide.md) ・ [安全とプライバシー](docs/privacy-and-safety.md) ・ [脆弱性の報告](SECURITY.md) ・ [設計](docs/architecture.md)

不具合と要望は [Issues](https://github.com/sny-tanaka/tanacode-ex/issues) へ。開発に加わる人は [CONTRIBUTING.md](CONTRIBUTING.md) を読んでください。

ライセンスは [MIT](LICENSE) です。同梱している第三者のソフトウェアとフォントには、それぞれのライセンスが適用されます。会社名と製品名は、それぞれの持ち主の商標です。
