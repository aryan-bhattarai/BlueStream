# Bluestream — Architecture & Feasibility

Status: draft v1 (2026-11-27). Covers the ten deliverables in `plan.md` §12.
Decisions marked **[D#]** are summarised in §11.

---

## 1. Bluetooth approaches across Windows, Linux and macOS

Two laptops must act as peers. Every Bluetooth option needs one side to act as a
*server* (it listens or advertises) and the other as a *client* (it connects). So
the questions are: can each OS take **both** roles, and how much glue code does
each one need?

| Approach | Windows 10/11 | Linux (BlueZ 5) | macOS 13+ | Notes |
|---|---|---|---|---|
| **Classic RFCOMM (SPP)** stream socket | ✅ Server + client via Winsock `AF_BTH` sockets; SDP registration via `WSASetService`. Same shape as BSD sockets. | ✅ Server + client via `AF_BLUETOOTH`/`BTPROTO_RFCOMM` sockets. SDP via the BlueZ D-Bus `Profile1` API (or a fixed channel). | ⚠️ Only through `IOBluetooth` (Obj-C, callback based): `IOBluetoothRFCOMMChannel` plus an SDP service record. Works, but it needs a run loop and native bindings. | Reliable byte **stream**. ~100–300 KB/s, link-level encryption once paired, no MTU fragmentation to manage. Needs OS pairing first. |
| **BLE GATT** (one side is peripheral, one is central) | ✅ Central (WinRT). ✅ Peripheral with `GattServiceProvider` (Win10 1803+, adapter dependent). | ✅ Central + peripheral through BlueZ D-Bus (the `bluer` crate). | ✅ Central + peripheral through CoreBluetooth. | Works on all three, but it is message-oriented with small MTU (23–517 B). You need write-with-response chunking, ~10–50 KB/s, and roles are asymmetric. Peripheral-mode support varies by adapter and driver. |
| **BLE L2CAP CoC** | ❌ No public API. | ✅ | ✅ | Ruled out because Windows lacks it. |
| **Bluetooth PAN / IP-over-BT** | ⚠️ PAN user role only (NAP deprecated). | ✅ | ❌ Removed. | Ruled out. |
| **TCP over LAN / localhost** (not Bluetooth) | ✅ | ✅ | ✅ | Trivial and fast. Useful as a dev/test transport and as an optional fallback. |

**Library landscape (Rust):** `btleplug` covers the BLE *central* role on all three
OSes but not the peripheral role. `bluer` covers RFCOMM and GATT on Linux only.
`windows` / `windows-sys` cover Winsock and WinRT. `objc2-io-bluetooth` and
`objc2-core-bluetooth` cover macOS. No crate offers a mature cross-platform
**RFCOMM server**, so we write thin per-OS adapters behind one interface.

**[D1] Recommendation: Classic RFCOMM is the primary transport. TCP is the
development and fallback transport. BLE GATT is a possible later transport.**

- RFCOMM is a stream. That matches our length-prefixed framing directly and
  gives far higher throughput than GATT.
- Windows and Linux expose RFCOMM as ordinary sockets. Each adapter is about 150
  lines of code with no extra dependencies.
- macOS is the expensive platform under either option. RFCOMM on macOS uses
  IOBluetooth, which is mature but callback-driven. It is scheduled for
  Milestone 8, after the protocol has been proven on Windows and Linux.
- Do **not** rely on Bluetooth link encryption alone. Its strength depends on the
  pairing mode, and some stacks allow "Just Works" pairing. Milestone 7 adds an
  application-layer authenticated channel (Noise XX, see §10) that runs over
  *any* transport.

Known caveats to validate in Milestone 1:

- Both laptops must be paired at the OS level first. RFCOMM sockets need it.
- On Linux, a client connecting to a Windows server can find the service by UUID
  via SDP. A Windows client connecting to a Linux server uses a **fixed channel**
  unless we register an SDP record. Milestone 1 uses fixed channel 22 on Linux.
- Bluetooth supervision timeouts (up to ~20 s) mean a dead link is not always
  reported promptly. We therefore send app-level heartbeats (`ping`/`pong`) and
  close links that go silent (see the engine's `liveness_timeout_ms`).

---

## 2. Technology stack

**[D2] Language: Rust (stable, 2021 edition).**

| Need | Choice | Why |
|---|---|---|
| FP fit | Rust enums + `match`, `Result`, immutable-by-default bindings, ownership | ADTs and exhaustive pattern matching are native. `Result` is the standard error model. Shared mutable state needs explicit `Mutex`/`RefCell`, so it is easy to spot. |
| Async shell | `tokio` (Milestone 3+); std threads in the Milestone 1 PoC | Blocking Bluetooth sockets are bridged on threads. |
| HTTP + WebSocket | `axum` | Small, composable, functional handler style (`Fn(Request) -> Response`). |
| MCP server | `rmcp` (official Rust MCP SDK), stdio transport | Agents launch `bluestream mcp`, which proxies to the daemon's local API. |
| CLI | `clap` | |
| Clipboard | `arboard` | Windows, macOS, and Linux (X11/Wayland). |
| Global hotkeys | `global-hotkey` | Windows, macOS, X11. On Wayland, use the compositor's shortcut that calls `bluestream send --selection`. |
| Tray / menu bar | `tray-icon` + `tao` event loop | Same stack Tauri uses, without the webview. |
| Notifications | `notify-rust` | |
| Persistence | Append-only JSON-lines event log (Milestone 7). SQLite is an option later. | The event log matches the event-sourced core: state = fold(events). |
| Serialization | `serde` + `serde_json` on the wire | Human-debuggable, Unicode-safe. The framing allows swapping in CBOR later. |
| Tests | built-in tests + `proptest` | |

Why not the alternatives:

- **Python** (bleak, bless, MCP SDK) is the fastest to prototype. But immutability
  and exhaustiveness are only conventions, and packaging a tray app with hotkeys
  is heavier (PyInstaller + pyobjc).
- **TypeScript/Node** has good discriminated unions. But its BLE peripheral
  support (`bleno`) is effectively broken on Windows and recent macOS, and
  Electron is not lightweight.
- **Haskell / OCaml / F#** have the best FP ergonomics but very little Bluetooth,
  tray, or hotkey support.
- With Rust, the result ships as a single small binary for each OS.

---

## 3. High-level system architecture

```
        Computer A                                         Computer B
┌──────────────────────────────┐                ┌──────────────────────────────┐
│  Tray UI   Hotkey/Clipboard  │                │  Tray UI   Hotkey/Clipboard  │
│      \        /              │                │      \        /              │
│   ┌──────────────────┐       │   RFCOMM /     │   ┌──────────────────┐       │
│   │ bluestream daemon│◄──────┼───TCP link─────┼──►│ bluestream daemon│       │
│   │  (engine + store)│       │  framed JSON   │   │  (engine + store)│       │
│   └──────────────────┘       │                │   └──────────────────┘       │
│      ▲ HTTP/WS 127.0.0.1     │                │      ▲ HTTP/WS 127.0.0.1     │
│  CLI │ MCP(stdio) │ scripts  │                │  CLI │ MCP(stdio) │ agents   │
└──────────────────────────────┘                └──────────────────────────────┘
```

One long-running **daemon** per machine owns the link and the message store.
Everything else talks to the daemon: the tray UI, the clipboard and hotkey
integration, the CLI, the MCP bridge, and arbitrary scripts. The tray UI
integration is in-process. The others use the authenticated localhost API.

---

## 4. Component architecture

```
                  ┌───────────────────────── imperative shell ─────────────────────────┐
 OS hotkey ─► hotkey adapter ─┐                                                          │
 OS clipboard ◄► clip adapter ┤                                                          │
 tray/notifications ◄─────────┤        Input            ┌──────────────── functional core ┐
 HTTP/WS API ◄───────────────►├────────────────────────►│ engine::step(state, input)       │
 MCP (via HTTP) ◄────────────►┤                         │   -> (state', [Effect])           │
 timers ─────────────────────►┤◄────────────────────────│ store / lifecycle / protocol      │
 link manager ◄─► transport ──┘        Effects           │ connection / retry / clipboard    │
   (rfcomm | tcp | ble)                                  └───────────────────────────────────┘
                  └──────────────────────────────────────────────────────────────────────────┘
```

- **Transport**: `connect(endpoint) -> Result<Link>` and `listen(spec) -> accept fn`.
  A `Link` is a byte reader, a byte writer, and a close function. Nothing above
  the transport knows about Bluetooth.
- **Link manager** (shell): runs the dial/accept and reconnect loop, driven by the
  pure `connection` state machine and `retry` policy. It turns bytes into
  `Input::FrameReceived` using the pure frame decoder.
- **Engine** (core): the single place that decides what happens. It handles
  handshake, dedup, acks, retries, queueing while offline, receipts, and liveness.
- **Store** (core): an immutable value inside the engine state. It holds records
  (message + direction + status), indexed by id and by conversation.
- **Interpreter** (shell): executes `Effect`s. It writes frames, arms timers,
  emits events to WebSocket subscribers, writes the clipboard, and shows
  notifications.
- **Clipboard/hotkey adapter** (Milestone 5): captures selected text, then asks
  the pure `clipboard::decide_capture` whether to send. It writes incoming text
  according to the pure `decide_incoming` policy.
- **Agent interface**: the HTTP/WS API is the source of truth. The CLI and the
  MCP server are thin clients of it.

---

## 5. Message protocol

### 5.1 Framing (transport-agnostic)

```
┌────────────┬──────────────────────────────┐
│ u32 BE len │ len bytes of UTF-8 JSON frame │      len ≤ 2 MiB (MAX_FRAME_BYTES)
└────────────┴──────────────────────────────┘
```

The decoder is a pure function: `decode(buffer) -> (frames, remainder)`. It
handles partial reads and coalesced writes. An oversized length is a protocol
error, and the link is closed.

### 5.2 Frames (peer ↔ peer)

```jsonc
{"t":"hello",   "protocol":1, "device_id":"laptop-a", "name":"Laptop A"}
{"t":"data",    "message":{ /* Message, below */ }}
{"t":"ack",     "message_id":"…"}                   // receiver stored it (= Delivered)
{"t":"receipt", "message_id":"…", "status":"read"|"processed"}
{"t":"ping",    "nonce":42}   {"t":"pong","nonce":42}
{"t":"bye"}
```

### 5.3 Message

```jsonc
{
  "message_id":      "01J…",            // 1–64 chars [A-Za-z0-9_.:-]; sender-generated (UUIDv7)
  "conversation_id": "01J…",            // same rules
  "sender_id":       "laptop-a",
  "recipient_id":    "laptop-b" | "*",  // "*" = whichever peer is paired
  "message_type":    "request" | "response" | "notification" | "system",
  "correlation_id":  "01J…" | null,     // REQUIRED for response, FORBIDDEN otherwise
  "content":         "any UTF-8 text…", // ≤ 1 MiB; preserved byte-for-byte
  "timestamp":       1764240000000,     // ms since epoch, sender clock
  "seq":             17,                // per-sender monotonic counter, used for ordering
  "metadata":        {"source":"clipboard"}   // ≤ 32 entries, key ≤ 64 B, value ≤ 1 KiB
}
```

- `status` is **local** state. It is never sent on the wire. The API reports it
  per record.
- Wire structs parse into domain types ("parse, don't validate"). A
  `MessageKind::Response { correlation_id }` cannot exist without its
  correlation id.
- Delivery is **at-least-once** at the transport level: retransmit until an ack
  arrives. Processing is **exactly-once**: the receiver dedups by `message_id`
  and re-acks duplicates.
- Ordering: one link preserves order. After retransmissions, history is ordered
  by `(sender, seq)`.

### 5.4 Lifecycle state machine

```
Outbound:  Created ─Enqueue─► Queued ─Transmit─► Sent(n) ─Acked─► Delivered ─RemoteRead─► Read ─RemoteProcessed─► Processed
                                 ▲                 │  ▲
                                 │          AckTimeout/LinkLost
                                 └──Requeue── Retrying(n) ─Transmit─┘
           Queued | Sent | Retrying ─GiveUp(reason)─► Failed(reason)      (terminal)

Inbound:   Received ─MarkRead─► Read ─MarkProcessed─► Processed
```

`lifecycle::transition(&Status, &Event) -> Result<Status, InvalidTransition>` is
total and pure. Transitions are monotonic: a later event never moves a record
backwards. Repeated acks and receipts are idempotent.

---

## 6. Local API (daemon, Milestone 3)

- Bound to `127.0.0.1:47800` by default. Binding elsewhere requires `api.bind`
  to be set explicitly.
- Auth: `Authorization: Bearer <token>`. The token is random, 256-bit, and
  generated on first run. It is stored in `<config_dir>/bluestream/api-token`
  with user-only permissions (0600 or a user-only ACL). Every request without it
  gets `401`. WebSocket clients send the token in the first message or in a
  `Sec-WebSocket-Protocol` value.

| Method | Path | Body / query | Returns |
|---|---|---|---|
| GET | `/v1/status` | – | `{device_id, peer:{id,name}|null, link:"up"|"down"|"connecting", queued:n}` |
| GET | `/v1/messages` | `?status=unread|all&direction=in|out&conversation_id=&since_seq=&limit=` | `[Record]` |
| GET | `/v1/messages/{id}` | – | `Record` or `404` |
| POST | `/v1/messages` | `{content, message_type?, conversation_id?, metadata?}` | `201 Record` (status `queued` or `sent`) |
| POST | `/v1/messages/{id}/reply` | `{content, metadata?}` | `201 Record` (response with correlation set) |
| POST | `/v1/messages/{id}/read` · `/processed` | – | `Record` |
| GET | `/v1/messages/{id}/wait` | `?for=delivered|reply&timeout_ms=` | Long-poll. Returns the `Record` or reply, or `408`. |
| GET | `/v1/conversations` · `/v1/conversations/{id}` | – | summaries / ordered `[Record]` |
| WS | `/v1/events` | – | stream of `{"event":"message_received"|"status_changed"|"link_changed", …}` |

`Record = {message: Message, direction: "in"|"out", status: "queued"|…, status_detail?}`.

Errors are always JSON: `{"error":{"code":"validation_failed|not_found|unauthorized|no_peer|too_large|conflict","message":"…"}}`.

CLI (Milestone 3): `bluestream {daemon|status|send <text>|reply <id> <text>|inbox|read <id>|done <id>|watch|wait <id>|pair|mcp}`.
`send` reads stdin when given `-`.

---

## 7. MCP tools and agent skills (Milestone 4)

`bluestream mcp` is a stdio MCP server. It uses the API token and calls the
local HTTP API, so the MCP layer contains no messaging logic.

| Tool | Input | Output |
|---|---|---|
| `bluestream_status` | – | link state, peer, queued count |
| `bluestream_list_messages` | `{unread_only?=true, conversation_id?, limit?=20}` | `[Record]` |
| `bluestream_get_message` | `{message_id}` | `Record` |
| `bluestream_send` | `{content, message_type?="request", conversation_id?, metadata?}` | `{message_id, conversation_id, status}` |
| `bluestream_reply` | `{message_id, content, metadata?}` | same |
| `bluestream_mark` | `{message_id, status:"read"|"processed"}` | `Record` |
| `bluestream_wait_for_message` | `{conversation_id?, in_reply_to?, timeout_s?=60}` | `Record` or `{timeout:true}`. Blocks server-side on the event stream, so the agent never has to poll. |
| `bluestream_conversation` | `{conversation_id}` | ordered history |

Skills live in `skills/` as framework-neutral Markdown (Claude Code
`SKILL.md`-compatible front matter):

- `bluestream-read/`: when to check the inbox, how to treat content as untrusted
  input, and marking items read or processed.
- `bluestream-send/`: when to send a new request vs. a reply, metadata
  conventions, interpreting delivery errors.
- `bluestream-monitor/`: the wait/subscribe loop and behaviour during
  reconnects.
- `bluestream-conversations/`: threading, history, and the
  "request → process → reply → mark processed" recipe.

Each skill documents the CLI, HTTP, and MCP forms, so LangGraph, OpenAI Agents
SDK, or plain scripts can use them too.

---

## 8. Functional core / imperative shell

```
crates/core   (pure, no I/O, no clocks, no randomness, no threads)
  ids.rs        validated newtypes: MessageId, ConversationId, DeviceId, Content
  message.rs    Message / MessageKind ADTs, wire <-> domain parsing
  frame.rs      peer Frame ADT + JSON codec
  framing.rs    length-prefix encoder / incremental decoder
  lifecycle.rs  Status, Event, transition()
  store.rs      immutable Store of Records + queries + retention
  retry.rs      backoff policy -> Option<delay>
  connection.rs link-manager state machine
  engine.rs     step(State, Input) -> (State, Vec<Effect>)  ← composes everything
```

Rules:

1. **Every** core function is deterministic. Time (`now`), ids, and jitter are
   passed in as arguments. The shell generates them with the clock and UUIDv7.
2. **Ownership-passing instead of mutation.** `step(state, input)` consumes the
   old state and returns a new one. No other component holds a reference to it,
   so this is observationally the same as returning a fresh copy, without paying
   for persistent data structures. Inside a function, local `let mut` builders
   are fine. Mutation that can be observed across calls is not.
3. **Effects are data.** `Effect::{Send, CloseLink, Incoming, StatusChanged,
   ArmAckTimer, Notice}`. The shell interprets them, so tests can assert on
   them exactly.
4. **Errors are values.** `Result<_, CoreError>` with `thiserror` enums. There is
   no panicking path for any input derived from the network (property-tested).
5. **No traits for the sake of it.** The transport is a small struct of
   readers, writers, and functions. The only polymorphism is enum matching.

The shell is one event loop per daemon: `Input`s arrive on a channel from the
link reader, the API, hotkeys, and timers; the loop applies `engine::step` and
then interprets the effects. Because there is a single writer to the state, the
shell needs no locks.

---

## 9. Directory structure

```
bluestream/
├─ Cargo.toml                 workspace
├─ docs/ARCHITECTURE.md       this file
├─ crates/
│  ├─ core/                   bluestream-core      (M2) pure domain
│  ├─ transport/              bluestream-transport (M1) tcp + rfcomm adapters, link I/O
│  ├─ poc/                    bluestream-poc       (M1) two-machine chat PoC (shell over engine)
│  ├─ daemon/                 (M3) event loop, HTTP/WS API, persistence
│  ├─ cli/                    (M3) `bluestream` binary (daemon, cli, mcp subcommands)
│  ├─ mcp/                    (M4) MCP tool layer over the API client
│  └─ desktop/                (M5–6) tray, hotkeys, clipboard, notifications
├─ skills/                    (M4) agent skill definitions
└─ packaging/                 (M8) msi / deb+AppImage / dmg recipes
```

---

## 10. Roadmap

| M | Deliverable | Exit criterion |
|---|---|---|
| **1** | Transport adapters (TCP, RFCOMM Windows/Linux) + `bluestream-poc` chat with reconnect | Two laptops exchange text both ways over RFCOMM. The link recovers after toggling Bluetooth or walking out of range. |
| **2** | `bluestream-core`: types, codec, framing, lifecycle, store, retry, engine | `cargo test` green, including property tests (roundtrip, chunked decoding, transition monotonicity, dedup idempotence). |
| 3 | Daemon + HTTP/WS API + CLI | Integration tests run two daemons over TCP on localhost. |
| 4 | MCP server + skills | A Claude Code agent on B answers a request sent from A. |
| 5 | Hotkey capture + clipboard policies + loop guard | Select → shortcut → text appears on the other machine. A reply lands in the clipboard. |
| 6 | Tray app, autostart, notifications, settings | |
| 7 | Noise XX authenticated encryption with pairing code (SAS), persistence/retention, fault-injection tests | |
| 8 | macOS IOBluetooth adapter, packaging for 3 OSes, install docs | |

---

## 11. Decision log

- **D1**: Primary transport is RFCOMM. TCP is for dev and fallback. BLE is
  deferred. Rationale: §1.
- **D2**: Rust. Rationale: §2.
- **D3**: JSON frames with a u32 length prefix. Debuggable. Max frame 2 MiB,
  max content 1 MiB.
- **D4**: At-least-once transmission + receiver dedup = effectively exactly-once
  processing.
- **D5**: The daemon is the single owner of state. CLI and MCP are API clients.
  The API is localhost-only with a bearer token.
- **D6**: The status lifecycle is local and never transmitted. The peer learns
  status through `ack` and `receipt` frames.
- **D7**: The recipient wildcard `"*"` allows composing messages before the first
  handshake. The pairing in Milestone 7 restricts the peer set to one device.
