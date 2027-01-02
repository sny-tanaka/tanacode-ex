# Safety and privacy

[日本語](privacy-and-safety.md) ・ [README](../README.en.md) ・ [Guide](guide.en.md)

- [How agents' actions are decided](#how-agents-actions-are-decided)
- [What runs without these checks](#what-runs-without-these-checks)
- [Which files agents can read](#which-files-agents-can-read)
- [Repositories you do not trust](#repositories-you-do-not-trust)
- [Ways in from outside](#ways-in-from-outside)
- [What is sent outside](#what-is-sent-outside)
- [Where data is stored and how to delete it](#where-data-is-stored-and-how-to-delete-it)

## How agents' actions are decided

**Agents carry out many actions without asking you.** Actions are decided in this order:

| Order | Decided by | Examples |
| --- | --- | --- |
| 1 | What was allowed earlier | Tools under "Tools that run without asking", actions you allowed for this session, tools allowed by a skill in use (see below) |
| 2 | A table of rules. Actions it considers safe run without asking | Creating, changing and deleting files in the working folder, added folders and the temporary folder; writing to [folders you registered](guide.en.md#folders-agents-can-write-to-without-asking) under `.claude/`; read-only commands; fetching public web pages; development commands such as builds, tests and formatters, and the repository's scripts; commits and normal pushes to the agent's own branch |
| 3 | An AI judgment, which allows or denies. It does not pass what it denies to you | Commands not in the table, pushing to a shared branch such as `main`, creating new files outside the working folder, opening external sites |
| 4 | The channel master or you | The actions under "Actions that cannot be undone" below, and actions too long to judge |

Joined commands (`&&`, `;`, `|`, `for` and so on) are split into parts, and the whole command is treated like its most dangerous part. Forms that cannot be read go to step 3.

For copying or moving a whole folder, extracting an archive and `git apply`, the names of the files inside are checked too. The command goes to step 3 if it would place or overwrite settings or instructions for agents, git or CI settings, `.env` and the like in the working folder, or if the names cannot be listed (`curl … | tar xz`, for example). For commands that rewrite whatever a search finds (`rg -l … | xargs sed -i ''`, for example), the names of the rewritten files are not checked.

### Actions that cannot be undone

For the actions below, the channel master is asked for agents in a channel, and you are asked for one-on-one agents. Both include actions of their sub-agents.

- Force pushing, and deleting a remote branch, tag or repository
- Deploying to production
- Publishing a package or release
- Making a payment
- Deleting cloud resources or database data
- Deleting or changing files outside the working folder, added folders and the temporary folder (for shell settings and the like, creating them too)
- Reading keys or passwords
- Sending files on this Mac to an outside service
- Setting up or starting an MCP server or language server that sends keys or passwords to a new destination

**When an agent in a channel wants to run one of these, it runs without asking you once the channel master allows it.** This includes force pushing, publishing and paying. The channel master is an AI, so it can be wrong. The reason it gave stays on the tool row in the agent's conversation or on the card in the thread.

- **Permission requests in a channel do not come to you.** When the channel master cannot answer because it is working or stopped, a card in the thread waits for its answer. You get no notification, and it is not listed among the things waiting for you in the inbox. You can still answer it first.
- The request is withdrawn when the channel master finishes three times without answering, when it is stopped, or when you reopen the app. The action does not run.
- **The channel master checks its own actions itself.** No other AI or person checks them.
- Secret values are not shown to the channel master either. It decides with the values hidden, from where they are sent and whether they are needed.
- For an MCP server that you denied before, the channel master is told that you denied it, and then decides.

Even these run without asking if the request you typed clearly asks for them. An AI decides whether it does. Only the request behind the current work counts, not requests from other work that has finished. If an agent has passed your request on to another agent, you can still withdraw it in the original conversation or thread. This includes messages you send while the agent is working, and a later instruction such as "do not push" wins. If a message sent during the work cannot be shown to the AI in full, for example because it has pasted text, it counts as not asked for. Pasted text, files, web pages and other agents' messages are not treated as your request. Tools you set to always allow in the settings also run without asking, including for actions that cannot be undone.

If the AI cannot give a judgment (a timeout, an error or no model for judging), it is tried once more. If that also fails, actions that can be undone are allowed. Actions that would lose uncommitted changes or a branch, and pushes to a shared branch, are denied. Ones that may contain an action that cannot be undone (such as commands that cannot be read) are handled as in step 4.

An action longer than 60,000 characters, such as a long saved workflow, cannot be shown to the AI in one piece. In a channel, the channel master reads all of it in parts and cannot allow it before it has read every part. For one-on-one agents, you are asked. Neither applies when Claude Code's classifier allows the action. An action is never allowed after showing only part of it.

- **Actions that cannot be undone are recognized by command names, arguments and paths.** Some cannot be recognized, such as what a repository's script or build does inside, and purchases or submissions made on a page in the built-in browser. When an argument passed to a script contains a word such as publish or deploy only as part of a name, like `publish_all`, it goes to step 3. The same applies when only the word release in a script's file name or arguments matches (such as `release.sh`), because it often just means a release build. If no judgment can be made, it is handled as in step 4.
- The judgment in step 3 is made by the channel master for channel members and their sub-agents, and by a separate model for other agents. **It is made by an AI, so it can be wrong.** It can also be influenced by instructions written in files or web pages. The channel purpose, which the channel master uses in its judgment, can also be rewritten by member agents. The channel master is told not to follow permissions written there, but it may still be influenced. A dangerous action may go through without you being asked.
- **An MCP server may start without you being asked, even one that is sent keys.** Starting a server whose settings have values written directly in `headers` or `env`, or one that is passed environment variables through `env` and the like, may go through on the judgment in step 3 alone. The same applies when an agent adds a server from the built-in list: if the key it needs is already in the keychain, the server starts with that key.
- With Claude Code and Codex, files are read and changed and commands are run with the CLI's own built-in tools. The CLI runs them, but tanacode-ex always receives each one first and puts it through the same steps 2, 3 and 4 as other connections. If it is not approved, it does not run. When Claude Code's auto mode is available, step 3 for commands and MCP tools is left to Claude Code's own classifier. tanacode-ex still judges reads and writes outside the working folder, writes to sensitive files, and deletions. You are still asked first about the actions in step 4. Actions you allowed with `permissions.allow` in your own Claude Code settings (the user settings, and `.claude/settings.local.json` when git does not track it) may run without the classifier's judgment.
- Antigravity also uses the CLI's own built-in tools. When the CLI asks before an action, tanacode-ex puts it through the same judgment, and refuses an action when it cannot tell what it would do. Actions you allowed with `permissions.allow` in the Antigravity CLI settings, and actions the CLI decides need no approval, such as some reads, may run without reaching tanacode-ex. When Antigravity is used to judge actions, tanacode-ex temporarily overrides the CLI's settings to deny its tools.
- If you turn on "Also use the MCP servers in Claude Code" in a connection's settings (off by default), MCP tools that Claude Code runs go through the same approval before they run.
- However, some extensions (mods) that you install in Claude Code yourself can change Claude Code's own approval step, and tanacode-ex cannot stop that. When it finds that a tool ran without approval, it shows a warning in the conversation.
- Only some secrets in the details of a permission request are hidden. When an MCP server is set up or started, values whose names look secret and passwords in URLs are hidden in the request to the model that judges it and in the saved request. When starting a server connected by URL, no header value written directly in the settings is saved. The card shown to you has the values, including header values, as written in the settings. However, `${…}` in `env` and headers is shown as written, without the contents of the key or environment variable (`${…}` in commands, arguments and URLs is replaced with its contents). After you reopen the app, a card cannot show the hidden values, so if you allow it you are asked again with the values shown. When a command or its arguments contain something that looks like a key (such as `--api-key value`), or a key in `env` contains characters other than letters, digits, `-`, `_`, `+`, `.`, `:` and a trailing `=` (such as `/` or `@`) or looks like a file name, it is treated as an action that cannot be undone (in a channel, the channel master is asked with the value hidden; for one-on-one agents, you are asked). **A server with a key of a common form such as `sk-…` or `github_pat_…` written in `env` goes to the judgment with the value hidden, and may start without you being asked.** Once you allow it, you are not asked again for the same settings in the same channel and working folder until you close the app, stop that server in the settings or deny another card for the same settings, even if the contents of the program they run change (denying does not stop a server that is already running). Values that cannot be recognized as secret by name or form (such as a key in the middle of a URL, or `-u user:password`) are not hidden and also go to the model that judges the request. Values in other requests, such as commands and MCP tool arguments, go as they are into the card, the request to the model and the saved data. Values an agent writes in the conversation also stay in the saved conversation. **Do not write MCP keys in a conversation or have an agent write them directly in the settings: enter them on the key card, or pass them in environment variables.**
- When an agent reads a web page, public sites are read without checks. Addresses inside your company or home network (such as `10.x`, `192.168.x` and `169.254.x`) and URLs that may contain secrets go through step 3. Addresses inside this Mac (such as `localhost`), sites you chose not to be asked about in this session and sites allowed by a skill in use are read without checks.
- Writing to sensitive files such as `.git`, `.env`, CI definitions and agent settings is not passed by step 2, even inside the working folder. It goes to step 3. However, if a skill in use allows `Edit` or `Write`, writing to `.env` and `.git` inside the working folder also goes through without checks.
- **This is not a sandbox.** Allowed commands run with your permissions. Builds and tests run the repository's code.

Keep important files backed up or under version control.

## What runs without these checks

The following go to neither step 3 (the AI judgment) nor step 4 (you).

- **Tools allowed by a skill**: A skill with `allowed-tools` is checked before it is used, and the one that allows it may be an AI. Once it is allowed, commands and tools that match `allowed-tools` run without checks for the rest of that turn. This also applies to skills in the repository.
  - **Once a broad permission such as `allowed-tools: Bash` is allowed, commands run without checks unless they fall under "Actions that cannot be undone".** Look at a skill's `allowed-tools` before you use it.
  - The same applies to commands embedded in the text of a skill. Those that fall under "Actions that cannot be undone" are still checked even if they match `allowed-tools`.
  - Only these still go through the usual checks: commands that write to a file with `>` and the like, commands that read from outside the working folder and added folders with `<`, commands whose syntax cannot be parsed, commands that pass a script an argument with a word such as publish or deploy as part of its name (like `publish_all`), commands where only the word release in a script's file name or arguments matches, and files outside those folders accessed with the file tools. `>` and `<` inside quotes and in the body of a here-document are not looked at, so if `Bash` is allowed, neither `bash -c '… > file'` nor a write inside `bash <<'EOF'` is checked.
- **Reinstalling dependencies**: Creating an agent's own worktree may run `npm install`, `pnpm install`, `yarn install` or `bun install`. This happens when the original folder has its dependencies installed and the lock file differs or `node_modules` could not be copied. Install scripts are not blocked, so scripts in dependencies may run with your permissions.
- **Actions inside the built-in browser**: Checks apply when opening an external site, running JavaScript on an external page, attaching a file, and leaving a page that asks for confirmation. **Clicks and typing after a page is open are not checked.** On a site where you are logged in, an agent may go as far as submitting or purchasing. Addresses inside this Mac, `*.local`, hosts you added in Settings and sites you saved a 1Password item for are not checked when opened either. **Sites you opened from the address bar (on the Mac or the phone) and sites that were allowed once can also be opened, read and operated by the agent in that tab without checks.** If you log in there, the agent can use the site while logged in.
- **Language servers of plugins**: Except for plugins installed by a repository (those with project scope and those in the working folder's `.claude/skills`), the language servers of all plugins installed in Claude Code start without checks when an agent works with files they handle. Some language servers may run build code from the repository you opened, with your permissions. Language servers of plugins installed by a repository are checked when they first start and when what they run has changed.
- **Starting some sub-agents**: Starting the sub-agent of a skill with `context: fork` is not checked. A workflow is checked once as a whole script before it runs, and the sub-agents it starts are not checked one by one. Each sub-agent uses your usage limits. Every action a sub-agent takes still goes through the usual checks (except tools allowed by a skill, as described above).
- **Web search and image generation**: This covers search and image generation on the provider's side and also [the search that opens Google Search](guide.en.md#web-search). Search terms are sent without asking.
- **Commands in Claude Code settings**: hooks and others (see [below](#repositories-you-do-not-trust)).

You can turn off the built-in browser, web search and image generation in Settings.

## Which files agents can read

**What an agent reads is passed to the connected model.**

- Files in the working folder and added folders are read without asking. **This includes `.env` and key files.** Keep anything you do not want to pass on out of the working folder.
- Files outside the working folder are also read without asking. For keys and credentials outside it (`~/.ssh`, `.env`, browser profiles and so on) the channel master is asked in a channel and you are asked for one-on-one agents, and shell settings and network locations go through the judgment.
- **Text on terminal screens is also read without checks.** This includes terminals you opened and the output of commands you typed, which any agent in the same channel can read. Secrets shown in a terminal may be passed to the model.
- **Programs in a terminal can write to the clipboard.** The app shows a notice when they do. They cannot read the clipboard.
- Conversations of other agents in the same channel and the diffs of their working folders, including uncommitted changes, are also read without checks.

## Repositories you do not trust

If a channel has two or more working folders, "working folder" on this page means all of them.

tanacode-ex does not show a screen asking whether you trust a folder. Before you choose one as a working folder, check the contents of `.claude/`, `.mcp.json`, `.tanacode/`, `CLAUDE.md` and `AGENTS.md`.

- **With a Claude Code connection, hooks, environment variables (`env`) and helper commands such as `apiKeyHelper` written in the folder's `.claude/settings.json` and similar files are used without confirmation.** This is because tanacode-ex runs the CLI as `claude -p`, where the CLI does not show its trust dialog ([official documentation](https://code.claude.com/docs/en/permissions#what-runs-before-you-trust-a-folder)).
- MCP servers in the repository's `.mcp.json` and `.tanacode/mcp.json` are checked (step 3 or 4) before they start.
- Commands embedded in the text of a repository's skill are checked. A skill's `allowed-tools` works as described under "What runs without these checks".
- Except for plugins installed by a repository, language servers of plugins start without checks even in a repository you do not trust (see "What runs without these checks").
- **Instruction files in the working folder (`CLAUDE.md`, `AGENTS.md`, and the personas in `.claude/agents` and `.tanacode/agents` given to agents) are read as instructions to agents, including the channel master that answers permission requests.** Agents may also rewrite these files in the working folder without asking you. Rewritten instructions take effect from the next request and can lead to dangerous actions being allowed. Use only folders you trust, and check the diff for changes you do not recognize.

## Ways in from outside

Both are off by default. **They are protected differently, so treat them as separate ways in.**

### Remote access (from your phone's browser)

- **Add only your own devices.** A registered device can do the same things as someone sitting at this Mac, including running commands in a terminal and using the built-in browser with the sites you are logged in to. Adding another person's device also lets them use your AI accounts, which may violate the companies' terms.
- tanacode-ex listens only inside this Mac (`127.0.0.1`). You set up any forwarder that reaches it from outside.
- Connections marked as coming through Tailscale Funnel are refused. **Other public tunnels cannot be told apart.** Do not use a forwarder that exposes it to the public internet.
- Registering needs a code shown on the Mac and approval on the Mac, and every login needs a passkey. [SECURITY.md](../SECURITY.md#リモート操作) (in Japanese) describes the protection in detail.

### Claude's Remote Control

- If you turn on "Turn on Remote Control" in a Claude Code connection's settings, you can ask that connection's agents for work from claude.ai and the Claude mobile app.
- This way in does **not** go through the passkey, device approval or Funnel refusal of remote access above. It relies on the login of your claude.ai account.
- Agents still run on this Mac for requests that arrive this way, and their actions go through the same checks.
- The conversation passes through Anthropic's service.

## What is sent outside

The author runs no server for the app, and nothing in it sends usage statistics or crash reports to the author.

| Destination | When and what |
| --- | --- |
| The provider of the connected model (Anthropic, OpenAI, Google, the URL you specified and so on) | Conversations, instructions, files, command output, terminal screens and web pages that agents read, images, your name and requests to judge actions. With Claude Code, Codex and Antigravity, the CLI does the sending, and the CLI's own traffic follows the CLI's settings |
| Ollama | Ollama on this Mac (`127.0.0.1:11434`). If you choose a [cloud model](https://docs.ollama.com/cloud), it runs on Ollama's servers and the content is sent there |
| claude.ai | When you turn on Claude's Remote Control. The conversations of that connection's agents |
| Google Search | When an agent on a connection without its own search searches the web. The search terms |
| Websites | When you or an agent opens, reads or operates a page |
| MCP servers and their authorization servers | When connecting, using tools, logging in with OAuth and renewing that login. When looking for a server, the search words are also sent to the official MCP Registry. If a connection's settings also use the MCP servers in the CLI, the CLI connects to the servers and connectors registered there |
| GitHub and other git hosts | Git operations, looking up the pull request for the current branch and posting a walkthrough to a pull request (the last two use `gh`) |
| Sources of Claude Code plugins | When you click Install on a card recommending a language server (`claude plugin install` fetches it) |
| Package registries | When dependencies are reinstalled in an agent's own worktree, and when an MCP server run with `npx` or a similar command starts (including Playwright and Brave Search in the built-in list) |
| Apple's push service | When you turn on phone notifications. The content is encrypted end to end; Apple receives only the target device, the sender's public key, a contact URL (this repository), the time and the size |
| Homebrew and GitHub | If installed with Homebrew. Checking for and downloading new versions |

Sites you open in the built-in browser receive the name and version of tanacode-ex in the User-Agent. In tabs that an agent is operating, they can also tell that the browser is being automated (`navigator.webdriver`).

Commands that agents run, plugins and hooks can communicate with other destinations too. The built-in browser is Chromium, so Chromium's own traffic may occur in addition to the pages you open. Translating replies into Japanese uses the macOS translation feature and happens on the Mac.

## Where data is stored and how to delete it

| Data | Location |
| --- | --- |
| Conversations, settings, images, built-in browser profile | `~/Library/Application Support/tanacode-ex/` |
| Wait times recorded while a phone is connected | `diagnostics/phone-wait.jsonl` and `phone-wait.1.jsonl` in the folder above |
| API keys and MCP keys entered in the app, MCP login tokens | `tanacode-ex` in the keychain |
| Sender key for phone notifications | `tanacode-ex.remote-push` in the keychain |
| Unsent requests, unsaved file edits and commit messages on your phone | The browser on that phone (`localStorage`) |
| Key that encrypts the built-in browser's cookies | `tanacode-ex Browser Safe Storage` in the keychain |
| Agents' own worktrees | `.tanacode/worktrees/` in each repository (branch names start with `tanacode/`) |

- Conversations are stored unencrypted in the database `tanacode.db`. Secrets written in a conversation stay there too.
- Text you are still writing on the phone is stored unencrypted. For a file you are editing, that is the whole file. It is deleted when you save, send or discard it, and all of it is deleted when you log out or register the phone again. If you remove the phone's registration on the Mac, it is deleted when that phone opens the page and connects to the Mac. **It can't be deleted from a phone that doesn't connect.** If you lose a phone, erase it with a service such as Find My.
- Wait times are recorded to find out why the Mac was slow to respond to the phone. Only times, numbers and the kind of processing are stored, up to 2 MB in total. Conversations, names, IDs and paths are not included, and nothing is sent anywhere.
- Header and environment variable values written directly in the MCP settings stay in the `mcp.json` settings file, not in the keychain.
- tanacode-ex does not read, store or relay the login credentials of Claude Code, Codex or Antigravity. The dedicated folder used to run Codex links to the CLI's login file, but tanacode-ex does not read its contents.
- You can change the data location with the environment variable `TANACODE_EX_DATA_DIR`. The keychain items stay the same.

To delete everything, quit the app and then:

1. If you installed with Homebrew, run `brew uninstall --cask --zap tanacode-ex`. Otherwise, delete `tanacode-ex.app` and the data folder above.
2. In Keychain Access, search for `tanacode-ex` and delete the items with the three names above. Homebrew does not remove them.
3. If agents' worktrees remain, check that they hold no changes you need, then remove them with `git worktree remove`.
4. Repositories where agents had their own worktrees still contain the following. If you do not need them, delete them in each repository. Another app, tanacode, uses the same names, so check the contents first.
   - **Backups of uncommitted changes from removed worktrees** (`refs/tanacode/backup/…`). These may include secrets that were being written. Find them with `git for-each-ref refs/tanacode/backup` and delete them with `git update-ref -d <name>`. The data itself remains until git cleans it up later.
   - Branches whose names start with `tanacode/`. Find them with `git branch --list 'tanacode/*'` and delete them with `git branch -D <name>`.
   - The line `/.tanacode/worktrees/` in `.git/info/exclude`.

Conversation logs and settings left by the Claude Code, Codex and Antigravity CLIs belong to those CLIs and remain.
