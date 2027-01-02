# Guide

[日本語](guide.md) ・ [README](../README.en.md) ・ [Safety and privacy](privacy-and-safety.en.md)

The basic idea is to **make channels for big things and use threads for individual requests**. Create a channel for each product or team, and post your requests there one at a time. Agents asked for something in a channel are told to reply in that post's thread, so conversations don't get mixed up.

- [Installation](#installation)
- [First setup](#first-setup)
- [Connections](#connections)
- [Web search](#web-search)
- [Everyday use](#everyday-use)
- [Using it from your phone](#using-it-from-your-phone)

## Installation

You need a Mac with Apple silicon and macOS 13 or later. Only translating replies into Japanese needs macOS 15 or later.

### Homebrew

```sh
brew install --cask sny-tanaka/tanacode/tanacode-ex
```

The app checks for a new version every hour and downloads it in the background. The app is replaced when you quit it or click the button to restart and update. You can turn off replacing on quit in Settings.

### Zip

Open the zip from [Releases](https://github.com/sny-tanaka/tanacode-ex/releases) and move `tanacode-ex.app` to the Applications folder. Installed this way, the app does not tell you about new versions.

### From source

You need:

- Rust 1.96 or later and Cargo
- cmake and ninja (`brew install cmake ninja`), used for CEF (Chromium embedded in the app), which the built-in browser uses
- Xcode Command Line Tools (`xcode-select --install`). The translation helper needs the macOS 15 SDK or later

The first build downloads CEF (about 200 MB).

```sh
git clone https://github.com/sny-tanaka/tanacode-ex.git
cd tanacode-ex
make app
open target/release/tanacode-ex.app
```

`cargo run` also starts the app, but the built-in browser works only when you launch the `.app`.

`make app` signs the app with a certificate on this Mac, looking for Developer ID first and then Apple Development. If you have neither, it still builds the app with an ad-hoc signature. Signing with Developer ID needs a network connection. When you are offline, you can build with `SIGN_IDENTITY="Apple Development" make app` if you have an Apple Development certificate. Run `make check-signing` to check how the finished `.app` is signed.

To try the app without touching your usual data, run `make try` after `make app`. Each run uses a new empty folder. To continue in the same state, pass the folder it prints: `make try TRY_DIR=…`. API keys you register under `make try` go into the same keychain as usual and stay there even if you throw the folder away. Delete the connection in the app when you no longer need it.

## First setup

1. On first launch, the app walks you through choosing your name and icon, registering a connection, creating an agent definition and creating your first channel. The agent definition sets the connection and model your agents use. Your connected models also see your name.
2. Create a channel for a product or team. Set its name, working folder and channel master, then add agents.
   If your backend and frontend live in separate repositories, for example, choose Add work folder… to give the channel two or more folders. See [Using several working folders](#using-several-working-folders).
3. Post one request in the channel with `@agent-name`. Write follow-up instructions and answers in that post's thread, and start a new post for a different request.

Agent definitions hold the setup for agents (instructions, connection, model, icon). Add, edit and delete them in Settings under Agent definitions. You can also add and edit them from Add agents in a channel. Pick a built-in icon or import an image in the window where you add the definition. You add agents to a channel from an agent definition, as many as you like from the same one. The setup is copied when you add an agent, so changing the definition later does not change agents you already have.

## Connections

| Connection | What you need |
| --- | --- |
| Claude Code | The [Claude Code](https://code.claude.com/docs) CLI, installed and logged in by you |
| Codex | The Codex CLI, installed and logged in by you (the one bundled with the ChatGPT app is also found) |
| Antigravity | The [Antigravity CLI](https://antigravity.google/docs/cli/reference/) (`agy`), installed and logged in by you |
| OpenAI API | An OpenAI API key |
| Google Gemini API | A Gemini API key |
| Ollama | [Ollama](https://ollama.com/) running on this Mac |
| OpenAI-compatible API | The URL to connect to (and an API key if it needs one) |

Charges, usage limits and terms follow your own agreement with each company. Terms can change, so check and follow them yourself. The fact that something works in tanacode-ex does not mean the company permits that use. Running several agents side by side uses correspondingly more.

### Claude Code, Codex and Antigravity

- tanacode-ex runs **the CLI that you installed and logged in to yourself**. It does not bundle any of them.
- tanacode-ex does not read, store or relay the CLI's login credentials. "Log in" under Connections in Settings only runs the company's own CLI login command in a terminal.
- When an agent stops at a usage limit, it resumes automatically after the limit resets (on by default; you can turn it off in Settings).
- Files are read and changed and commands are run with the CLI's own built-in tools. Each one goes through tanacode-ex's approval before it runs. When Claude Code's auto mode is available, the AI judgment of commands and MCP tools is left to Claude Code. As with other connections, edits inside the working folder go through without asking and diffs are shown. Tools the CLI does not have (channels, notes, questions, the browser and so on) come from tanacode-ex.

The terms for Claude Code are in the official [Legal and compliance](https://code.claude.com/docs/en/legal-and-compliance) page. Among other things, it says:

- Advertised usage limits for Pro, Max and Ultra plans assume ordinary, individual usage.
- Third-party developers are not permitted to offer Claude.ai login in their own applications, or to route requests through plan credentials on behalf of their users.

If the environment variable `ANTHROPIC_API_KEY` is set, Claude Code run from tanacode-ex uses that API key instead of your plan login ([official documentation](https://code.claude.com/docs/en/authentication)). **Usage is then billed as API usage, by the amount used, to the owner of the key, not counted against your plan** ([cost documentation](https://code.claude.com/docs/en/costs)). Unset the variable if you mean to use your plan.

Each Claude Code connection can have its own settings folder, for example `~/.claude-work` (passed to the CLI as `CLAUDE_CONFIG_DIR`). Since Claude Code 2.1.347, `CLAUDE.md` and `rules` in `~/.claude` are not loaded when a folder is set. To keep using them, add `@~/.claude/CLAUDE.md` to that folder's `CLAUDE.md` and make its `rules` a symlink to `~/.claude/rules`.

The terms for Codex are in [OpenAI's policies](https://openai.com/policies/). Codex's built-in browser, computer control and similar tools are turned off. When Codex cannot pass its approvals to tanacode-ex (an old version, or a Mac with rules set by an administrator), its built-in commands are turned off too, and files and commands go through tanacode-ex's tools. Conversations do not load your `~/.codex/config.toml`. When checking the model list and login status, the CLI is called as usual, so it may read that file.

Antigravity runs as `agy acp` in the mode that asks before acting. If that mode cannot be set, the request does not start. Actions you allowed with `permissions.allow` in the Antigravity CLI settings (`~/.gemini/antigravity-cli/settings.json`), and actions the CLI decides need no approval, such as some reads, may run without going through tanacode-ex's approval.

#### Also use the MCP servers in the CLI

Some MCP servers, such as Slack's, only accept registered apps. If you already connected them in Claude Code or Codex, turn on "Also use the MCP servers in Claude Code" or "Also use the MCP servers in Codex" in the connection's settings, and agents on that connection can use them too (off by default).

- This covers connectors you added on claude.ai or ChatGPT, and servers added with `claude mcp add`, `codex mcp add` or a plugin.
- It uses the CLI's own sign-ins. If you have not signed in yet, do so in the settings of claude.ai or ChatGPT, or with `claude mcp login` or `codex mcp login` in a terminal.
- Each tool call goes through the same approval as tools from other MCP servers. The approval card shows the server's name as "Claude Code …", "Codex …" or "ChatGPT …".
- Servers in the work folder's `.mcp.json` are not started by the CLI. As before, tanacode-ex checks them and then connects.
- For Codex, one more Codex runs in the background just for MCP. It never runs a model, so it uses none of your plan's limits.

### Gemini API

The [Gemini API Additional Terms of Service](https://ai.google.dev/gemini-api/terms) (the version effective March 23, 2026) include the following rules. Read the current version before you use it.

- You must be 18 or older. The service is for developers building for professional or business purposes, not for consumer use.
- You may use it only in the [available countries and regions](https://ai.google.dev/gemini-api/docs/available-regions).
- Only the paid services may be used when making an app that uses the API available to users in the European Economic Area, Switzerland or the United Kingdom. In those regions, use a key on the paid services.
- On the unpaid services, what you send and the responses are used to improve Google's products, and people may read them. Do not send confidential or personal information. On the paid services, they are not used to improve products.

### Starting a local LLM server automatically

Add a start command to an OpenAI-compatible connection and tanacode-ex starts your local LLM server when you send a request, then stops it when unused (10 minutes by default).

- The server also starts when you refresh the model list.
- The start command runs on this Mac with your permissions, exactly as you typed it, even when the connection's URL points to another machine.
- You can change the time before stopping for each connection, or choose never to stop.
- Only servers started by the app are stopped. They are also stopped when you quit the app.

### Effort

Effort (reasoning strength) is chosen in the order connection → model → effort. Set the default under "Default connection, model, and effort" in Connections in Settings, and change it per agent if you like. Available levels depend on the model.

## Web search

Claude Code, Codex, Antigravity, OpenAI and Gemini 3 or later models use their provider's web search.

With Ollama, OpenAI-compatible APIs, models before Gemini 3, and OpenAI models that do not accept web search, when an agent searches, **tanacode-ex opens a Google Search page in a built-in browser that is not shown on screen, and reads the titles, URLs and snippets of the results**.

- The search terms are sent to Google without asking you. The page opens in a profile that is separate from the regular built-in browser and is not saved to disk, so your logins there are not used.
- If a CAPTCHA or consent page appears, the results cannot be read and the agent gets an error.
- Google's [Terms of Service](https://policies.google.com/terms) have rules about automated access. If you do not want to use this, turn off web search in the agent's settings.

## Everyday use

### Reports and the work behind them

A channel shows the posts agents write and the questions and permission requests for you. Output from work in progress stays in each agent's own conversation. Click `@agent-name` to open it. When the channel master allows a member's permission request or answers its question, that is recorded with the reason on the tool row in the member's conversation. Permission to start an MCP server is recorded only in the channel master's conversation.

Agents can attach results such as screenshots, videos and reports to the posts that report them. Images are shown in the post and enlarge when you click them. Text, code and PDFs open in the editor; videos, audio, Office documents and the like open in the default macOS app. Scripts also open in the editor as text and are not run. Apps, installers, archives, documents that can contain macros and the like are shown in Finder instead. The files are not copied, so if you move or delete the original, the post shows "File not found". Deleting a post keeps the original files.

When work stops because of an error or a usage limit, it is shown under the post that asked for the work.

You are notified on your Mac, on your phone and at the bottom right of the app when you are mentioned in a channel or thread. This includes questions and permission requests addressed to you there. Reminders you set on a post with "Remind me" also notify you when their time comes. Finished work, errors, usage limits and requests in one-to-one conversations do not notify you, so check the sidebar and the Inbox for them. The same goes for an agent that waits for you to log in to an MCP server or enter a key, even during work in a channel: it is shown in the sidebar and the Inbox without a notification.

Mentions of you and things waiting for your answer are collected in the Inbox in the sidebar. Threads lists the threads from every channel, most recent reply first. You can name a thread from its header or by right-clicking it. You can also ask an agent to name one. Agents never change or remove a name you gave. Press ⇧⌘A to open the things waiting for your answer one by one, in the same order as the Inbox.

### Mentions and completion

Type `@` in the input box to pick a member, or a file when you are in an agent's conversation. There, `/` picks a command or skill.

A channel post without a mention notifies no one and stays as a note. Turn on "Respond to posts without a mention" in the members dialog, and your posts without a mention, in the channel and its threads, reach the channel master.

- Agents' posts and posts that mention someone else are not sent.
- The master replies only when needed. Posts you write while it is working arrive together when it is done.
- This is a setting of the channel and stays when you change the master.

### Sending requests in a row

You can send the next request while an agent is working. It waits above the input box under Queued, and queued requests start in the order you sent them once the current work finishes or you stop it. Until a request starts, you can cancel it with ×, which puts its text and attachments back in the input box. If the work fails, the remaining requests are held; click Start or send another request.

Requests you send during work do not wait for the work to end: they reach the agent one at a time at the next break in the work, when a tool finishes. The queue says "These reach the agent at the next break in the current work", and a request moves into the conversation once it has arrived, together with its images and files. This covers requests you send from the agent's own input box and replies in the thread the agent is working on. These still start after the work:

- Requests from other threads or channels, scheduled requests, and requests from other agents
- Requests that start with `/`, such as skills
- Requests with images, when the model at work cannot read images (the text never arrives without them)
- Requests sent during work that uses no tools, or to a service or an older CLI version that does not accept messages in the middle of work

To interrupt right away, use the stop button.

If the Claude Code, Codex or Antigravity CLI exits while a request is being delivered, you may see "Couldn't confirm it arrived". The request is not sent again automatically, so that it never arrives twice. Check the conversation and click Send again if needed (Ask again for a reply in a thread).

Claude Code, Codex and Antigravity agents keep their CLI running and wait for the next request. After the time you set without use, the CLI is closed and the agent goes offline; the next request starts it again and it answers from where the conversation left off. The power button in the conversation header switches it too.

### Tidying long conversations (optimized compaction)

When the context passes the share you set, the agent writes what is left to its memo, clears the conversation and resumes from the memo (no summary is made). If a single turn runs long, it stops 10 points higher (at most 90%), once the running tool finishes.

Usage is measured by the CLI for Claude Code, Codex and Antigravity, and estimated from the text length elsewhere. The context size comes from the connection for each model. A value you enter in Settings becomes the limit, and a size set on an agent takes priority over it.

### Deleting old archives automatically

Choose a number of days in Settings, and archives with no activity for that long are deleted.

- Deleting a channel also deletes its conversations, member agents and memos. After an agent is deleted, its posts in channels keep their name and icon.
- Worktrees are removed first. Uncommitted changes are backed up, and branches with commits that exist only on this Mac are kept.
- Channel masters and anything working, waiting for you or scheduled are not deleted.

### Who decides what is allowed

Work inside the working folder and the temporary folder, read-only actions, development commands and pushes to the agent's own branch are allowed by the rules and simply run. Joined commands are split into parts and checked too.

For actions the rules do not settle, an AI allows or denies them. The channel master decides for channel members. The model you pick under "Model for judging" in Settings decides for one-on-one agents, channel masters themselves and their child agents; it gets no conversation or tools.

**Actions that cannot be undone**, such as force pushing, deploying to production, publishing, paying, changing files outside the working folder, reading keys and sending files to an outside service, run without asking if you clearly asked for them in your request. If you did not, the channel master answers for agents in a channel, and you answer for one-on-one agents.

Permission requests in a channel do not come to you. When the channel master is working, a card in the thread waits, and the channel master answers it once it is free. The channel master checks its own actions itself. Actions too long to show the AI in one piece, such as a workflow of more than 60,000 characters, are read in parts by the channel master, which decides after reading all of it. For one-on-one agents, you are asked. For the full list, see [Privacy and safety](privacy-and-safety.en.md#actions-that-cannot-be-undone).

For tools you turn off, agents don't get the instructions either. Tools for channels, other agents and memos are always available.

### Folders agents can write to without asking

Everything under `.claude/` may be read as settings or instructions, so each write there is judged. If you keep design documents or research notes in a folder such as `.claude/design-briefs`, add it to "Folders agents may write to without asking" under Permissions in Settings, and agents can write there without a judgment. The list starts out empty.

- You can register folders under `.claude/`, as a path relative to the working folder. Settings folders such as `agents` and `skills` can't be registered.
- Even inside a registered folder, files whose names are read as settings or instructions, such as `settings.json`, `agents`, `skills`, `commands`, `workflows`, `hooks` and `CLAUDE.md`, are still judged.
- Deleting, moving, copying whole folders and writes that leave the folder through a symbolic link are also still judged. The setting does not apply to added folders or to the second and later working folders.
- In Claude Code's auto mode, Claude Code itself may stop a command that writes there.

Only you can change the list. Agents and files in a repository can't. It is not shown in the settings on your phone.

### Sites the built-in browser opens without asking

Agents can open and use the sites you list under Permissions in Settings without asking. For other sites an AI decides, and sites it allows open without asking you. Sites with a 1Password item, sites you opened in the same tab and sites already allowed skip that check too.

### Continuing in a thread

Above the input box, a thread shows the agents working on its requests and the requests that are still queued. Use the stop button at the end of a row to stop that agent. To see the work in progress, open the agent's conversation. Selecting the channel in the sidebar brings back the thread you had open. In the conversation, click the heading of a request to open the thread it came from.

When the window is too narrow to show the side panel next to the editor, only the one you chose last is shown. Click the icon of the open panel again to go back to the editor. The original layout returns when you widen the window.

Once an agent has been mentioned with `@agent-name` in a thread, your later replies there reach it without the `@`. This includes agents mentioned in the thread's original post, and agents mentioned by other agents.

- If several agents have been mentioned in the thread, your reply reaches all of them. Each agent is told to stay quiet if the reply isn't meant for it.
- To ask just one of them, write `@agent-name`. That reply reaches only the agent you name.
- An agent that can't use tools, such as an image model, needs the `@` when other agents have been mentioned in the thread.
- Posts written by agents still reach only the members they mention.

### Quoting and replying

Hover over a post and click the quote icon, or right-click it and choose Quote and reply. If you select text first, the same action quotes only that text. Click a quote to go to the original post.

Quoting alone doesn't reach an agent, so write `@agent-name` in your text to ask for something. (An agent already mentioned in the thread gets your reply without it. If the channel's "Respond to posts without a mention" setting is on, posts without a mention go to the channel master.) In a one-on-one conversation, your message arrives with or without `@`.

### Opening files

Paths of files that exist, such as `src/app.rs:120`, turn purple; click one to open it in the editor on the right.

### Using several working folders

When you create or edit a channel, choose Add work folder… to give it two or more working folders. Every agent can read and write files in all of them.

- Agents already in the channel can use a folder you add from their next request. A folder you remove is no longer given to them, but the worktrees made there stay until the agent is archived.
- If a folder is a git repository, each agent except the channel master gets its own worktree and branch in each repository.
- Commands and relative paths start in the first working folder. Agent personas and the project's MCP server settings (`.mcp.json` and `.tanacode/mcp.json`) are taken only from the first folder. `AGENTS.md` and skills are used from every folder.
- The explorer, search and source control show one folder at a time. Click the folder icon in the icon bar on the left to switch. For a terminal, choose the folder when you open it.

### Search posts

Press ⌘F to search the posts in the channel you are viewing. To search file contents, press ⇧⌘F.

### Changing the display size

Choose Zoom In, Zoom Out or Actual Size from the View menu, or press ⌘+, ⌘- or ⌘0. The zoom level is kept the next time you start the app. When it isn't 100%, it appears in the status bar below your channels and conversations; click it to go back to 100%. The setup screen shown before you create your first channel has no status bar, so choose Actual Size from the menu there.

While an image is open in the editor, ⌘+ and ⌘- zoom the image. To zoom the whole window instead, click the message box first.

### Skills and plugins

tanacode-ex reads skills in the Claude Code format and parts of the plugins installed in Claude Code (skills, commands, agents, workflows and so on). See [Safety and privacy](privacy-and-safety.en.md#what-runs-without-these-checks) for how tools allowed by a skill are handled.

When a workflow script calls another workflow, write the name directly, like `workflow('review')`. The confirmation shows what the called workflow does, so a name passed as a variable or an expression causes an error.

## Using it from your phone

### Remote access

You can operate tanacode-ex on this Mac from your phone's browser. It is off by default; start it under Remote access in Settings.

> **Add only your own devices.** Read [Ways in from outside](privacy-and-safety.en.md#ways-in-from-outside) before you start.

1. tanacode-ex listens only inside this Mac (`127.0.0.1`), so set up a forwarder yourself to reach it from outside, such as Tailscale's `tailscale serve`.
2. Enter the https URL your forwarder gives in Settings.
3. Click Add device and scan the QR code shown on the Mac with your phone's camera to open the page (registration stays open for 10 minutes). On iPhone and iPad, open it in Safari, choose "Add to Home Screen", and open it again from the Home Screen. You can register and log in only there, because the key used to log in is kept in the Home Screen app.
4. If the registration code field on the phone is empty, type the code shown on the Mac, then register. Type the number shown on the phone into the Mac to approve it.

Switch screens with the tabs at the bottom of the phone.

- **Channels**: your channels. Unread channels are bold, and mentions of you show as a number. When an agent inside is working, waiting for your reply or waiting for a background command to finish, its small face shows on the right of the row (a face waiting for your reply has a yellow ring and dot; one waiting for a background command has a terminal mark). The cards at the top open posts with replies (threads), items waiting for you and posts saved for later.
- **Agents**: one-to-one conversations with agents, grouped under their channels. Agents waiting for your reply are gathered at the top. From "Agent definitions" at the top, you can add and edit definitions (the settings that agents start from when you add them to a channel).
- **Inbox**: confirmations waiting for you, mentions of you and stamps on your posts.
- **Search**: finds channels, agents and posts.

In channels and threads you can post, reply, mention, attach images and files, and answer confirmation and question cards. Touch and hold a post to add a stamp, reply in a thread, quote it, copy it, save it for later or set a reminder; on your own posts you can also edit and delete. In a conversation with an agent, touch and hold a message or a reply to quote it, copy it or select text. Replies are shown with their headings, lists, tables and diagrams, and return to the original text while you select from them. Replies and posts that are not in Japanese can be translated into Japanese when the app is set to Japanese (translation runs on the Mac). Scroll up to load earlier messages.

Tap an image to open it full screen. Pinch or double-tap to zoom, swipe sideways for the other images in the same post, and pull down to close. Images and PDFs opened in Files and mermaid diagrams zoom the same way.

Images and videos that agents attach to posts can also be viewed and played on the phone. If a file can't be opened there, tapping it shows the reason.

Tap a video (MP4, MOV or WebM) to play it. Nothing is loaded until you play it. If your device doesn't support the format, use Save to download the file. You are signed out after 30 minutes without any action, even while a video is playing.

In the message box for an agent, type `/` for commands and `@` for files. The to-do progress and running tasks appear above the message box, where you can stop commands.

Use the clock button in the message box to schedule a post or a message to an agent. Scheduled items are listed above the message box, where you can send them now, change the time or cancel them. A cancelled item goes back into the message box. The Mac must be running for it to be sent.

Touch and hold a post that has replies to name its thread. Tap a mention in a post to open the conversation with that agent, or tap the path of a file in the working folder to open it. You can narrow the inbox to unread items.

Unsent text is kept on the phone and can be opened from Drafts in the channel list. Drafts are not shared with the Mac. Unsaved file edits and commit messages are also kept on the phone, so you can continue when you open the same screen. Logging out deletes all of them. It also stops notifications to that phone. To get them again after you log in, press the bell button again.

When you deny a confirmation, you can say why. You can't allow a long command until its full text has loaded; allow it on the Mac if it is too long to show on the phone. You can also answer requests to act in the browser and questions from MCP servers. Signing in to an MCP server, entering keys, and opening a page that a question needs are done on the Mac.

From the top right of a channel, a thread or a conversation with an agent, you can open the terminal, files, changes and browser (what does not fit is under "…"). In a channel you see the terminals open for that channel on the Mac, and you can open them, type in them and end them. "End terminal" asks first, and also stops the running processes.

Tap a channel's title to see its members. From Add agents there, choose an agent definition to add an agent to the channel.

In a conversation with an agent, tap its name to open its settings. You can edit its name, icon, connection, model and instructions, make it the channel master, save it as an agent definition, and archive it. You can also start optimized compaction, switch it online or offline, export the conversation, review finished tasks and change its added folders. Added folders are chosen from the Mac's home folder and external disks. Restore an archived agent from Archived agents in the channel's member list. When you archive an agent (or remove it from the channel), its own worktree is deleted automatically once you can no longer undo. While that agent's background commands are running, the deletion waits for them to finish. While a terminal tab is using the worktree, the deletion waits until you close the tab. A folder used by another agent or channel, or by a terminal tab of an archived channel, is not deleted, and you are told why. Uncommitted changes are backed up and branches with commits that exist only on this Mac are kept, but files git does not track, such as `.env`, are lost. Archiving a channel does the same for all of its members. A worktree stays if you quit the app before it is deleted, or if it could not be deleted. An agent whose worktree is still there shows Clean up worktree.

Tools in an agent's settings turns provider tools such as web search on or off, and shows the state of MCP servers, where you can stop or reconnect a server and allow its tools one by one. You can also answer recommendations for language server plugins and confirm plugin commands on the cards above the message box.

Tap a channel's name and open Overview to see its purpose, what to remember, progress, remaining work and requests for you, and to add, edit, check off or delete cards. From an agent's settings you can open its memo and the breakdown of its context.

In Files you can search by file name or file contents, and preview Markdown (including mermaid diagrams) and PDFs. For an agent's files, use Comment on lines to add comments that are sent with your next message. When an agent starts a walkthrough it appears above the message box, and you can step through it on your phone in sync with the Mac. Changes can be shown as a tree. In Browser you can open a URL in a tab and change the page width.

In Search you can narrow posts by channel and author, and include archived channels.

Under You in the … menu you can change your status, your name and icon, and your custom stamps. Pictures for the icon and stamps come from the photos on your phone.

Usage in the … menu shows how much of each account's usage limits you have used and when they reset.

Settings at the bottom of You lets you change the default connection and model, language, notifications, automatic compaction, automatic deletion of old archives, and permissions, and shows plugins that could not be loaded. Adding connections, signing in, remote control and app updates stay in the settings on your Mac.

Create a channel from New channel in the channel list. Choose its working folder from inside your Mac's home folder or an external disk, or make a new one. With two or more working folders, the member list and the agent settings show Files and Changes for each folder. Channel settings below the member list lets you change the name and working folders, turn "Respond to posts without a mention" on or off, and archive the channel. Restore it from Archived channels in the channel list.

Under Agents, Agent definitions lets you add, edit and delete definitions. A new one can start from a definition file, such as those in `.claude/agents`, and its icon can be a photo from your phone. Editing a definition does not change agents that are already in a channel.

Under Agents, Open Existing Conversation lets you choose a Claude Code conversation on your Mac and continue it as an agent in a channel.

### Notifications

A registered phone can receive the same notices as the Mac notifications even while the page is closed (Web Push). Notices go only through Apple's push service; nothing is sent to Android.

1. On iPhone (iOS 16.4 or later), open tanacode-ex from the Home Screen (step 3 of Remote access above explains how to add it).
2. Tap the bell in the top bar and allow notifications. Tap it again to stop.

Nothing is sent while your status is "Busy" or while you are looking at that conversation. Notices are sent while you are "Away". The notification text also appears on the lock screen (you can hide it in the iPhone settings).

### Claude's Remote Control

If you turn it on in a Claude Code connection's settings (off by default), you can also ask for work from claude.ai and the Claude mobile app. It is a separate way in from remote access and is [protected differently](privacy-and-safety.en.md#claudes-remote-control).
