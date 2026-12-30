<p align="center"><img src="assets/logo-text.png" alt="tanacode-ex" width="420"></p>

<h1 align="center">Goodbye, AI fatigue.</h1>

<p align="center">
  Stop chasing walls of AI output.<br>
  Ask in a thread. The agents work it out among themselves and report back.<br>
  A macOS app for working with a team of AI agents in channels.
</p>

<p align="center"><a href="README.md">日本語</a> ・ <b>English</b></p>

<p align="center">
  <img src="assets/readme/channel-en.png" width="100%" alt="The shop-site channel with three requests, each showing its number of replies. In the thread open on the right, @lead, @coder and @reviewer move the work along with mentions, and a “Done” report comes back at the end">
</p>

## What you get

- **No play-by-play to follow** — A channel shows what agents post and what they need to ask you, not the output of work in progress. When you want the details, open an agent and look.
- **Conversations that stay separate** — Make a channel for each product or team, and keep each request in its own thread, as you would in Slack.
- **Agents that work together** — They can mention each other to hand over work or ask for a review. A channel master hands out the work and answers members' permission requests.
- **Your choice of AI, mixed** — Pick Claude Code, Codex, Antigravity, OpenAI, Gemini, Ollama or any OpenAI-compatible API for each agent.
- **Check results on the spot, ask from anywhere** — An editor, diffs, a terminal and a browser sit right next to the channel. You can also ask for work and get reports on your own phone.

## Install

You need a Mac with Apple silicon and macOS 13 or later.

```sh
brew install --cask sny-tanaka/tanacode/tanacode-ex
```

To install from a zip or from source, see [Installation](docs/guide.en.md#installation) in the guide.

## Get started

1. Open the app and connect at least one AI
2. Create a channel for a product or team, and choose its working folder and agents
3. Post one request with an `@name` mention, and carry on in that post's thread

See the [guide](docs/guide.en.md) for more.

## Before you use it

- **This is an unofficial app.** It is made by an individual, is not affiliated with Anthropic, OpenAI, Google, Slack or others, and is not endorsed or sponsored by them.
- **Agents do many things without asking you.** Rules and an AI decide what to let through, but they can be wrong, and some actions are not checked at all. Commands run with your permissions, without a sandbox. [Details](docs/privacy-and-safety.en.md#how-agents-actions-are-decided)
- **Conversations and the files agents read are sent to the AI providers you connect.** Agents may read files such as `.env` in the working folder without asking. The author runs no server. [Details](docs/privacy-and-safety.en.md#what-is-sent-outside)
- **Costs and terms are between you and each provider.** Claude Code, Codex and Antigravity run as the copies you installed and logged in to yourself. [Details](docs/guide.en.md#connections)

## More

[Guide](docs/guide.en.md) ・ [Safety and privacy](docs/privacy-and-safety.en.md) ・ [Reporting a vulnerability](SECURITY.md) (Japanese) ・ [Architecture](docs/architecture.md) (Japanese)

Bugs and requests go to [Issues](https://github.com/sny-tanaka/tanacode-ex/issues). If you'd like to contribute, see [CONTRIBUTING.md](CONTRIBUTING.md) (Japanese).

Licensed under [MIT](LICENSE). Bundled third-party software and fonts are covered by their own licenses. Company and product names are trademarks of their respective owners.
