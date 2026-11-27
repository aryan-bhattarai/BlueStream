# bluestream

A private text bridge between two computers over Bluetooth, for people and AI agents.
Select text on one machine and it shows up on the other. Agents on either side can read it and reply.

Design and rationale: [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).

## Getting started (new install)

1. **Pair the two computers** in each OS's Bluetooth settings. On Linux also run
   `bluetoothctl trust <MAC>` (see Pairing notes below).
2. **Install on each computer:**
   - Windows: `powershell -ExecutionPolicy Bypass -File scripts\install.ps1 -Autostart`
     (needs [Rust](https://rustup.rs) to build). This installs to `%LOCALAPPDATA%\Programs\bluestream`,
     adds a Start-menu entry, puts `bluestream-cli` on your PATH and starts the app.
     `-Uninstall` removes it again.
   - Linux: `scripts/install.sh` installs a headless background service plus `bluestream-cli`.
3. **Connect them.** On one computer, open the panel and go to **Settings → Connection**. Choose
   "Connect to the other computer", pick it from your paired devices, then click **Apply & restart**.
   The other computer keeps the default, "Wait for the other computer to connect".
4. **Optional, for agents:** Agent tab → **Add to Claude Code** and **Install skill**
   (or run `bluestream-cli setup-agent`).

## What the two programs are

- **`bluestream`** is the app itself. On Windows it's the tray icon and panel; on Linux it's the
  background service (`--headless`). It keeps the Bluetooth link and your message history.
- **`bluestream-cli`** is a command for terminals, scripts and AI agents. It talks to the
  running app, e.g. `bluestream-cli send "hi"`, `bluestream-cli inbox`, `bluestream-cli mcp`.

## Using it (Windows)

`bluestream.exe` runs in the background with a tray icon. The icon's colour shows the connection:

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
| **Send** | Type or paste text, then **Send** (or Ctrl+Enter). **Send clipboard** sends what you copied. Click a sent message to copy it again. Status: *queued*, then *delivered*, then *seen*; *done* means an agent on the other side marked it handled. |
| **Agent** | One-line setup for Claude Code or any MCP client, the API token, and agent activity. |
| **Settings** | Which computer to connect to, behaviour toggles, start with Windows, quit. |

**Three ways to send text:**
1. Type it in the **Send** tab.
2. Select text anywhere and press **Ctrl+Alt+C**.
3. Turn on **Select mode** (panel footer or tray menu). Any text you select with the mouse,
   by dragging or double-clicking, is sent automatically.
   - Terminals work: they're copied with Ctrl+Insert instead of Ctrl+C, so nothing running in
     them gets interrupted. Password managers and bluestream itself are skipped.
   - Text that looks like a password or key is skipped.
   - The same selection isn't sent twice within 10 s.
   - Text that just arrived from the other computer isn't echoed back.
   - Your clipboard's text content is restored after each capture.

**Notifications and clipboard** (Settings → Sending & receiving, or the panel footer):
- Notify when text arrives.
- Notify when text is sent by select mode or Ctrl+Alt+C.
- Auto-copy incoming text to the clipboard.

**Replying from a Linux machine** (no GUI there yet):

```sh
bluestream-cli inbox                     # shows ids
bluestream-cli reply <id> "your answer"  # or pipe it:  some-command | bluestream-cli reply <id> -
bluestream-cli send "new message"
```

An AI agent on that machine can do the same through MCP (`bluestream-cli setup-agent`).

Settings live in `%APPDATA%\bluestream\config.json` and history in `history.json`. If something
misbehaves, see `bluestream.log` in the same folder.

## Agents

Agents talk to the running app on the same computer. They never touch Bluetooth directly.

```sh
# Claude Code (exact path is shown in the Agent tab)
claude mcp add bluestream -- "%LOCALAPPDATA%\Programs\bluestream\bluestream-cli.exe" mcp
```

The MCP tools are `bluestream_status`, `bluestream_list_messages`, `bluestream_send`,
`bluestream_reply`, `bluestream_mark`, `bluestream_wait_for_message` and `bluestream_conversation`.
The agent skill is in [`skills/bluestream/SKILL.md`](skills/bluestream/SKILL.md).

Scripts can use the CLI or the HTTP API on `127.0.0.1:47800`. Every request needs
`Authorization: Bearer <token from %APPDATA%\bluestream\api-token>`.

```sh
bluestream-cli send "hello"            # or: echo text | bluestream-cli send -
bluestream-cli inbox                   # unread incoming
bluestream-cli reply <id> "answer"
bluestream-cli wait --timeout 60       # block until something arrives
```

## Linux (headless for now)

```sh
./bluestream --headless --mode listen --address rfcomm --name "Ubuntu"   # waits on RFCOMM channel 22
./bluestream-cli inbox
```

The Ubuntu test laptop runs this under `~/bluestream/run-bluestream.sh`, which restarts it if it exits.
The Linux log records only message IDs and sizes, never content.

## Pairing notes

- Pair the two computers in the OS first. On Linux also run `bluetoothctl trust <MAC>`. Otherwise
  BlueZ forgets the pairing when Bluetooth is switched off, and Windows then fails with
  `os error 10051`.
- Windows may list the other laptop as "Connected audio". That's harmless.

## Build

```sh
cargo test --workspace                      # 59 tests: core, transport, app, API/MCP end-to-end
cargo build --release -p bluestream         # bluestream.exe + bluestream-cli.exe
# Linux binaries from Windows (needs `pip install ziglang` + `cargo install cargo-zigbuild`):
cargo zigbuild --release -p bluestream --target x86_64-unknown-linux-gnu.2.35
```

| Crate | Role |
|---|---|
| `crates/core` | pure functional core: protocol, lifecycle, store, engine, select-mode rules |
| `crates/transport` | TCP + Bluetooth RFCOMM (Windows Winsock, Linux BlueZ) |
| `crates/app` | service, HTTP API, MCP, CLI, and on Windows the tray, popup, select mode and autostart |

## Status

| Milestone | State |
|---|---|
| 1. Bluetooth communication | ✅ validated Windows 11 ↔ Ubuntu 22.04 (reconnects, queueing, exactly-once, 707 KB messages) |
| 2. Functional core | ✅ |
| 3. Service, local API, CLI | ✅ |
| 4. MCP server + agent skill | ✅ (tested over stdio and end-to-end) |
| 5. Clipboard, select mode, hotkeys | ✅ Windows |
| 6. Tray app, notifications, autostart | ✅ Windows |
| 7. App-level encryption / pairing code | not started (currently relies on Bluetooth pairing encryption) |
| 8. Linux/macOS GUI, installers | not started |
