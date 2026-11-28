# bluestream

A private text bridge between two computers on the same network, for people and AI agents.
Select text on one machine and it shows up on the other. The other side (a person or an AI
agent) can answer, and the answer **streams back live**, including onto a **phone teleprompter**.

Design and rationale: [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).

## Getting started

1. **Install on both computers.** They must be on the same Wi-Fi/LAN.
   - Windows: `powershell -ExecutionPolicy Bypass -File scripts\install.ps1 -Autostart`
     (builds with [Rust](https://rustup.rs)). It installs to `%LOCALAPPDATA%\Programs\bluestream`,
     adds a Start-menu entry, puts `bluestream-cli` on PATH and starts the app.
     `-Uninstall` removes it again.
   - Linux / macOS: `scripts/install.sh` installs a background service plus `bluestream-cli`.
2. **Pair them.**
   - Computer **B** keeps the default, "Wait for the other computer". Its pairing code is in
     Settings → Connection, or run `bluestream-cli pair`.
   - On computer **A**, open Settings → Connection and choose **Connect to the other computer**.
     Click B in **Found on your network** (or type its IP), enter B's pairing code, then **Apply & restart**.
   - Headless: `bluestream --headless --mode connect --address <B's IP> --code <code>`.
3. **Allow it through the firewall.** The first time, Windows asks whether bluestream may use
   the network: allow it on **private** networks.
4. **Phone teleprompter (optional).** Go to Settings → Teleprompter and scan the QR code with your phone.
5. **Agents (optional).** In the Agent tab click **Add to Claude Code** and **Install skill**, or run
   `bluestream-cli setup-agent`.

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
`bluestream_reply`, `bluestream_mark`, `bluestream_wait_for_message`, `bluestream_conversation`
and `bluestream_stream`. The skill is [`skills/bluestream/SKILL.md`](skills/bluestream/SKILL.md),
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
