# bluestream

A private text bridge between two computers on the same network, for people and AI agents.
Select text on one machine and it shows up on the other. The other side (a person or an AI
agent) can answer, and the answer **streams back live**, including onto a **phone teleprompter**.

Design and rationale: [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).

## Quick start: two computers, one command each

Both computers must be on the same Wi-Fi/LAN.

- **Main computer:** the one you use. Questions are sent from here; answers appear on its
  phone teleprompter.
- **Helper computer:** runs the AI agent that answers as you, from your profile.

Set up the **helper first**, then the main computer. On each one:

```sh
git clone https://github.com/aryan-bhattarai/BlueStream && cd BlueStream

# Linux / macOS
scripts/install.sh

# Windows (PowerShell)
powershell -ExecutionPolicy Bypass -File scripts\install.ps1
```

The installer:
1. Installs Rust if it's missing (on Windows, also the C++ build tools; on Linux, a C compiler).
2. Builds and installs bluestream.
3. Sets it to start automatically (a systemd user service on Linux, sign-in startup on Windows).
4. Starts the **setup wizard** (`bluestream-cli setup`; run it again any time).

**On the helper, the wizard:**
- shows this computer's address and **pairing code**;
- sets up the agent: paste an **Anthropic API key** (console.anthropic.com → API keys; it's
  checked, then stored only on this computer) and pick a model, or choose Claude Code / another
  MCP agent instead;
- fills in your **profile**, the agent's knowledge base: a form in your browser, or questions in
  the terminal over SSH. It covers name, role, experience, skills, work history, education,
  projects, stories, salary/notice, how you talk, and things to never mention, plus your
  **CV** (PDF, .txt or .md; PDFs are read by Claude).

**On the main computer, the wizard:**
- finds the helper on the network and checks its pairing code;
- turns on the phone teleprompter and prints a **QR code**. Scan it once; the link never changes.

**Using it:** on the main computer, select the interviewer's question anywhere (or turn on select
mode) and press **Ctrl+Alt+C**. The helper's agent answers in your voice and the answer streams
onto your phone word by word.

- Edit your profile later: `bluestream-cli profile` (opens the form).
- Agent status / on / off: `bluestream-cli agent [on|off]`.

### The answering agent

The built-in agent (helper computer) calls the Claude API directly:
- **Model:** `claude-opus-5-5` by default; Sonnet 5.5 or Haiku 5.5 can be chosen for speed.
- **Persona:** answers as you, in first person: short (1–3 sentences), casual and human, with
  no extra words, labels or formatting.
- **Facts:** comes only from your knowledge base, and never invents employers, dates or numbers.
  If something isn't covered, it says so the way a person would.
- **Non-questions:** inputs that aren't something you'd respond to (noise, fragments) are skipped
  silently.
- **Context:** the last few exchanges go along with each question, so follow-ups make sense.
- **Your data:** your profile and CV are sent to Claude with each question, with prompt caching
  for speed and cost.

To change how it answers, write your own instructions in `agent-instructions.md` in the data
folder (the default is used while it's absent). Knowledge files live in the data folder's
`knowledge/` subfolder; any extra `.md` or `.txt` you put there is used too.

**No API key? Use an MCP agent instead.** Choose "Claude Code or another MCP agent" in the
wizard. It registers bluestream's MCP server and installs the `bluestream-interviewee` skill.
Then run `claude "/bluestream-interviewee"` on the helper: the agent loads your persona and
knowledge base with the `bluestream_persona` tool and streams its answers with
`bluestream_stream`. Any MCP client can do the same.

> **Use it responsibly.** Many employers don't allow AI assistance during interviews. Check the
> rules, or use it for mock interviews and practice.

### Manual pairing (no wizard)

- Computer **B** keeps "Wait for the other computer". Its code is in Settings → Connection, or
  run `bluestream-cli pair`.
- On **A**, Settings → Connection → **Connect to the other computer**: pick B from the list, enter
  the code, then **Apply & restart**.
- Headless: `bluestream --headless --mode connect --address <B's IP> --code <code>`.
- The first time, Windows asks whether bluestream may use the network: allow it on **private**
  networks.

## What the two programs are

- **`bluestream`** is the app itself. On Windows it's the tray icon and panel; on Linux/macOS it's
  the background service (`--headless`). It keeps the connection and your message history.
- **`bluestream-cli`** is a command for terminals, scripts and AI agents. It talks to the
  running app: `bluestream-cli send "hi"`, `inbox`, `reply`, `stream`, `mcp`…

## Using it (Windows)

The tray icon's colour shows the connection:

| Icon | Meaning |
|---|---|
| 🔵 blue | connected to the other computer |
| 🟠 amber | connecting |
| ⚪ grey | not connected (messages are queued and sent later) |
| red dot | you have unread messages |

**Open the panel:** click the tray icon or press **Ctrl+Alt+B**. Esc or clicking elsewhere hides it.

| Tab | What it does |
|---|---|
| **Receive** | Incoming text. Click a message to copy it; the sender then sees it as *seen*. **↩ Reply** answers it, and the reply is linked to that message. |
| **Send** | Type or paste text, then **Send** (or Ctrl+Enter). **Send clipboard** sends what you copied. Click a sent message to copy it again. |
| **Agent** | One-click setup for Claude Code / any MCP client, the API token, and agent activity. |
| **Docs** | How everything works, built into the app. |
| **Settings** | Connection and pairing, teleprompter and QR code, toggles, start with Windows, quit. |

**Ways to send text:**
1. Type it in the **Send** tab.
2. Select text anywhere and press **Ctrl+Alt+C**.
3. Turn on **Select mode** (**Ctrl+Alt+S**). Anything you select with the mouse, by dragging or
   double-clicking, is sent automatically.
   - Terminals work: they're copied with Ctrl+Insert, so running programs aren't interrupted.
   - Password managers are skipped, and so is text that looks like a password or key.
   - The same selection isn't sent twice within 10 s.
   - Text that just arrived isn't echoed back.
   - Your clipboard is restored afterwards.

### Shortcuts (every toggle has one)

| Shortcut | Action |
|---|---|
| **Ctrl+Alt+B** | open / hide the panel |
| **Ctrl+Alt+C** | send the selected text |
| **Ctrl+Alt+S** | select mode on/off |
| **Ctrl+Alt+A** | auto-copy incoming text to the clipboard on/off |
| **Ctrl+Alt+N** | notification when text arrives on/off |
| **Ctrl+Alt+M** | notification when text is sent on/off |
| **Ctrl+Alt+T** | phone teleprompter sharing on/off |
| **Ctrl+Alt+R** | reconnect |

Each toggle pops up a notification saying ON or OFF. To change a shortcut, edit `"hotkeys"` in
`%APPDATA%\bluestream\config.json` (e.g. `"select_mode": "Ctrl+Shift+F9"`; empty string disables it),
then restart. The same toggles are in the tray icon's right-click menu.

## Phone teleprompter

Every bluestream computer can serve a teleprompter page on port **47802**. Settings → Teleprompter
shows its link and QR code; `bluestream-cli prompter` prints the link.

- The page shows everything the other computer sends, large, **word by word while it is being
  written**. What this computer sent is hidden (or shown small with **Hide mine** off).
- **Phone controls** (tap the screen to show them): A−/A+ text size, **Follow** (keep the newest
  text in view), **▶ Scroll** (steady scrolling with adjustable speed), **Mirror** (for prompter
  glass), **Hide mine**, Clear, full screen. The screen stays awake.
- **Scan once.** The link never changes (it survives app restarts). The page keeps its connection
  alive with heartbeats and reconnects by itself when the phone wakes or the network blips,
  catching up on anything it missed. The dot in the top-right corner is green while live.
- The link contains a secret key. Anyone on your network who has it can read the conversation,
  so turn sharing off (**Ctrl+Alt+T**) when you don't need it.

**Streaming a reply** from the other computer, so it appears live on the teleprompter:

```sh
bluestream-cli inbox                                  # find the request's id
some-command | bluestream-cli stream --reply-to <id>  # e.g. claude -p "…" | bluestream-cli stream --reply-to <id>
```

Agents do the same with the `bluestream_stream` MCP tool.

## Agents

Agents talk to the running app on the same computer through the MCP server or the local API.

```sh
bluestream-cli setup-agent     # installs the skill + registers the MCP server with Claude Code
```

The MCP tools are `bluestream_status`, `bluestream_list_messages`, `bluestream_send`,
`bluestream_reply`, `bluestream_mark`, `bluestream_wait_for_message`, `bluestream_conversation`,
`bluestream_stream` and `bluestream_persona`. The skill is [`skills/bluestream/SKILL.md`](skills/bluestream/SKILL.md),
and `bluestream-cli skill` prints it.

Scripts can use the CLI or the HTTP API on `127.0.0.1:47800`. Every request needs
`Authorization: Bearer <token from the data folder's api-token file>`.

```sh
bluestream-cli send "hello"            # or: echo text | bluestream-cli send -
bluestream-cli inbox                   # unread incoming
bluestream-cli reply <id> "answer"
bluestream-cli wait --timeout 60       # block until something arrives
bluestream-cli discover                # bluestream computers on the network
```

## Linux / macOS

```sh
./bluestream --headless                                   # wait for the other computer (prints address + pairing code)
./bluestream --headless --mode connect --address 192.168.1.20 --code ABCD-EFGH
./bluestream-cli inbox
```

Other flags: `--name`, `--port`, `--prompter on|off`, `--prompter-port`, `--api-port`.
Settings persist in `~/.config/bluestream/config.json`. The log records only message ids and
sizes, never content. There's no desktop window on Linux/macOS yet; use the CLI and the
teleprompter page.

## Network & security

| Port | What | Reachable from |
|---|---|---|
| 47801/tcp | connection between the two computers (WebSocket) | local network, needs the pairing code |
| 47802/tcp | teleprompter page | local network, needs the viewer key in the link |
| 47803/udp | discovery broadcasts (name + port only, no secrets) | local network |
| 47800/tcp | agent/CLI API | this computer only, needs the API token |

Traffic stays on your local network but is **not encrypted**. Use bluestream on networks you trust.

## Build & test

```sh
cargo test --workspace                      # unit, property and end-to-end tests
cargo build --release -p bluestream         # bluestream(.exe) + bluestream-cli(.exe)
# Linux binaries from Windows (needs `pip install ziglang` + `cargo install cargo-zigbuild`):
cargo zigbuild --release -p bluestream --target x86_64-unknown-linux-gnu.2.35
```

| Crate | Role |
|---|---|
| `crates/core` | pure functional core: protocol, lifecycle, store, engine (incl. streaming), select-mode rules |
| `crates/transport` | WebSocket link with pairing-code auth, LAN discovery |
| `crates/app` | service, HTTP API, MCP, CLI, teleprompter, and on Windows the tray, panel, hotkeys and select mode |
