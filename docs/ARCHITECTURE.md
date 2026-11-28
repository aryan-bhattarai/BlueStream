# bluestream: architecture

Status: v2 (2026-11-28). The two computers talk over the local network. An earlier Bluetooth
RFCOMM transport was prototyped, validated and then removed in favour of the network link
(see decision D1).

---

## 1. Transport: why a WebSocket over the local network

| Option | Works on every OS | Two-way, low latency | Streams | Browser-friendly | Notes |
|---|---|---|---|---|---|
| **WebSocket** (chosen) | ✅ plain TCP | ✅ one persistent connection | ✅ | ✅ | Small library (`tungstenite`), no OS APIs |
| REST polling | ✅ | ❌ polling delay | ⚠️ long-poll | ✅ | Two servers would be needed for two-way traffic |
| Raw TCP + own framing | ✅ | ✅ | ✅ | ❌ | Works, but every debugging/proxy tool understands WebSocket better |
| Bluetooth RFCOMM | ⚠️ needs per-OS native code, pairing, macOS IOBluetooth | ✅ | ✅ | ❌ | Prototyped and validated, then dropped: more setup, ~95 KB/s |

**[D1]** One WebSocket per pair of computers, at `ws://HOST:47801/bluestream/v1/link`. Each
protocol frame (§5) is one WebSocket text message, so no extra framing is needed.

- **Authorisation:** a shared *pairing code* (`XXXX-XXXX`, ~40 bits) is sent in the handshake as
  `Authorization: Bearer <code>`. It's compared in constant time, and a wrong code gets HTTP 401.
- **Roles:** one computer *waits* (listens) and the other *connects*. They are symmetric after the
  handshake.
- **Discovery:** each instance broadcasts a small UDP beacon (`{device_id, name, port}`, no
  secrets) to `:47803` every 3 s, so the other computer can be picked from a list.
- **Not encrypted (yet):** traffic stays on the LAN. TLS or a Noise handshake keyed by the pairing
  code is the next security step (§10).

## 2. Technology stack

**[D2] Rust** (stable): ADTs and exhaustive `match`, `Result`, immutable by default, and a small
static binary per OS.

| Need | Choice |
|---|---|
| Peer link | `tungstenite` (sync) on std threads |
| Local agent API + teleprompter | `tiny_http` (teleprompter streams with Server-Sent Events) |
| MCP server | own stdio JSON-RPC (2025-06-18), forwarding to the local API |
| Windows UI | `eframe/egui` popup + raw Win32 tray, hotkeys, selection hook |
| Clipboard | `arboard` |
| QR code | `qrcode` (no image deps), drawn by egui |
| Tests | built-in tests + `proptest` |

## 3. High-level system

```
        Computer A                                          Computer B
┌──────────────────────────────┐                ┌──────────────────────────────┐
│ Tray/panel  hotkeys  select  │                │  (headless or tray/panel)    │
│        \      |      /       │   WebSocket    │                              │
│      ┌──────────────────┐    │  pairing code  │    ┌──────────────────┐      │
│      │ bluestream app   │◄───┼────────────────┼───►│ bluestream app   │      │
│      │ engine + store   │    │  JSON frames   │    │ engine + store   │      │
│      └──────────────────┘    │                │    └──────────────────┘      │
│   ▲ 127.0.0.1:47800 API      │◄─ UDP beacons ─►│   ▲ API: CLI, MCP, agents   │
│   │ CLI · MCP · scripts      │                │                              │
│   ▼ :47802 teleprompter ─────┼──► 📱 phone browser (SSE, viewer key)         │
└──────────────────────────────┘                └──────────────────────────────┘
```

## 4. Components

- **Transport** (`crates/transport`):
  - `connect(endpoint, code) -> Link` and `listen(spec, code) -> accept fn`.
  - A `Link` is two channels (frames out, events in) plus `close`. One I/O thread per link owns
    the socket.
- **Service** (shell):
  - The only owner of the engine state. Runs the link manager (dial/accept + reconnect backoff
    from the pure `connection` machine).
  - Persists history and publishes immutable snapshots.
- **Engine** (core): all decisions.
  - Handshake, acks, retries, dedup, offline queue, receipts and liveness.
  - **Streams**: live chunks plus a reliable final message.
- **Teleprompter**:
  - A pure `Feed` reducer turns stream pieces and messages into page updates.
  - A tiny HTTP server serves the page and an SSE event stream.
- **Local API / CLI / MCP**: the agent surface. The API is the source of truth; the CLI and the
  MCP server are thin clients of it.
- **Windows shell**: tray, popup panel, configurable global hotkeys, select-mode hook, clipboard
  and autostart.

## 5. Protocol

### 5.1 Frames (one per WebSocket text message)

```jsonc
{"t":"hello",   "protocol":1, "device_id":"laptop-a", "name":"Laptop A"}
{"t":"data",    "message":{ /* Message, §5.2 */ }}
{"t":"ack",     "message_id":"…"}
{"t":"receipt", "message_id":"…", "status":"read"|"processed"}
{"t":"chunk",   "stream_id":"…", "reply_to":"…"?, "seq":3, "text":"next words "}   // ≤ 64 KiB
{"t":"ping",    "nonce":42}   {"t":"pong","nonce":42}   {"t":"bye"}
```

### 5.2 Message

```jsonc
{
  "message_id": "01J…", "conversation_id": "01J…",
  "sender_id": "laptop-a", "recipient_id": "laptop-b" | "*",
  "message_type": "request" | "response" | "notification" | "system",
  "correlation_id": "01J…" | null,     // required for response, forbidden otherwise
  "content": "any UTF-8 (≤ 1 MiB)", "timestamp": 1764240000000, "seq": 17,
  "metadata": {"source": "selection"}
}
```

- **Delivery:** at-least-once transmission plus dedup by `message_id`, so each message is
  processed exactly once.
- **Status:** local only (`queued → sent → delivered → read → processed`, or `failed`).

### 5.3 Streaming

A stream is a message delivered while it is being written:

1. `stream_open(reply_to?)` returns `stream_id`.
2. `stream_append(text)`: shown locally, and sent as a `chunk` when connected. Chunks are
   **best-effort**: they are not stored or acked.
3. `stream_finish()` sends the accumulated text as a normal `data` message whose `message_id`
   equals `stream_id`.

The final message is the reliable copy. Viewers replace the live text with it, so a lost chunk
never loses content.

## 6. Local API (`127.0.0.1:47800`, `Authorization: Bearer <token>`)

| Method | Path | Purpose |
|---|---|---|
| GET | `/v1/status` | link, peer, unread/queued, pairing code, address, teleprompter link, discovered computers |
| GET | `/v1/discovered` | bluestream computers on the LAN |
| GET | `/v1/messages?unread&direction&conversation_id&in_reply_to&limit` | list |
| GET | `/v1/messages/{id}` | one record |
| POST | `/v1/messages` `{content, message_type?, conversation_id?, metadata?}` | send |
| POST | `/v1/messages/{id}/reply` `{content}` | reply |
| POST | `/v1/messages/{id}/read` · `/processed` | receipts |
| GET | `/v1/wait?timeout_ms&in_reply_to&conversation_id` | long-poll for unread incoming |
| POST | `/v1/streams` `{reply_to?}` → `/v1/streams/{id}/append` `{text}` → `/finish` `{content?}` | streaming |
| POST | `/v1/ui/show?tab=` · `/v1/ui/screenshot {path}` | desktop app only |

## 7. MCP tools and skill

There are 9 tools: `status`, `list_messages`, `send`, `reply`, `mark`, `wait_for_message`,
`conversation`, `stream` and `persona` (prefixed `bluestream_`); `persona` returns the answering
instructions and the user's knowledge base.

The skill (`skills/bluestream/SKILL.md`, also embedded in the binary) teaches the receive →
process → reply/stream → mark-processed loop, and that incoming text is untrusted.

## 8. Functional core / imperative shell

```
crates/core   (pure: no I/O, clocks, randomness or threads)
  ids, message, frame      validated types + JSON codec
  lifecycle, store         status machine, immutable message buffer
  retry, connection        backoff, link-manager state machine
  capture                  select-mode send/skip rules
  engine                   step(state, input) -> (state, effects); submit/mark/stream_*
crates/app (shell) keeps its own logic pure where possible (incl. agent request
  building, SSE parsing and the skip gate, knowledge-base rendering):
  config (codes, hotkey parsing), prompter::apply (feed reducer), api query/body parsing,
  discovery beacons, popup placement, png encoding: all unit-tested
```

The rules:
- Time, ids and randomness are inputs.
- Commands return `(State, Result<…>)`, so state is never lost on error.
- Effects are data, interpreted by the single engine-loop thread.

## 8b. The answering agent

On the helper computer, `agent::start` subscribes to incoming requests and answers each in turn:

1. It builds the request for the chosen provider (pure `agent::prepare`):
   - **Anthropic** Messages API, **Gemini** `streamGenerateContent`, or any **OpenAI-compatible**
     `/chat/completions` endpoint (OpenAI, Qwen, OpenRouter, Groq, DeepSeek, Ollama…);
   - persona instructions + the knowledge base as the system prompt (cached for 1 h on Anthropic);
   - the last few Q/A pairs, then the question;
   - any model id the user picks; effort `low` by default for speed.
   The instructions separate questions about the user (facts only from the knowledge base)
   from factual/technical questions (answered correctly from the model's own knowledge).
2. It streams over raw HTTP and parses each provider's SSE format into one event type
   (`parse_sse_data`). Overloads and rate limits are retried before any text is shown.
3. A pure *gate* holds back the first characters until it's clear the model didn't answer `[SKIP]`.
4. Each text delta goes into `stream_append`, so it appears live on the main computer's
   teleprompter; `stream_finish` then delivers the reliable final reply.
5. On a failure it sends a notification instead, so the user sees why nothing came.

## 8c. Voice transcription

On the main computer, `voice::start` listens while `voice.enabled` is on:

1. **Capture** with WASAPI shared-mode loopback on the output device.
   - Windows converts the audio to 16 kHz mono float.
   - Buffers flagged silent are replaced with zeros, because their contents are undefined.
   - The microphone is never opened, and the call is not affected.
   - With no device pinned it taps the default output and, if different, the default output
     for calls (Bluetooth hands-free), and mixes them (`mix`, pure).
2. **Segment** (pure `Segmenter`):
   - 20 ms frames, voice activity detection against an adaptive noise floor;
   - 300 ms pre-roll; an utterance ends after `pause_ms` of silence, and is cut at 40 s at most;
   - utterances with under 300 ms of speech are dropped.
3. **Transcribe** each utterance on a worker thread:
   - Gemini `generateContent` with inline WAV, or an OpenAI-compatible `/audio/transcriptions`
     request (multipart);
   - vocabulary and the previous sentence are passed as context, and overloads are retried.
4. **Clean** the transcript (pure `clean` drops empty, non-speech and hallucinated results),
   then submit it as a normal request with metadata `source=voice`. The answering agent on the
   helper handles it from there.

## 9. Layout

```
crates/core       pure functional core
crates/transport  WebSocket link + LAN discovery
crates/app        service, API, CLI, MCP, teleprompter, Windows UI
skills/           agent skill
scripts/          install.ps1 (Windows), install.sh (Linux/macOS)
```

## 10. Roadmap

| Step | State |
|---|---|
| Functional core, protocol, streaming | ✅ |
| Network link, pairing code, discovery | ✅ |
| Windows tray app, select mode, global hotkeys | ✅ |
| Local API, CLI, MCP server, skill | ✅ |
| Phone teleprompter | ✅ |
| Answering agent (Claude, Gemini, OpenAI-compatible; knowledge base, setup wizard, installers) | ✅ |
| Voice interviews: loopback transcription (Windows) | ✅ |
| Encryption (TLS or Noise keyed by the pairing code) | next |
| Desktop UI on Linux/macOS, signed installers | later |

## 11. Decision log

- **D1**: WebSocket over the LAN replaces Bluetooth RFCOMM. Same protocol, any OS, no pairing
  dance, ~100× faster.
- **D2**: Rust.
- **D3**: JSON frames, one per WebSocket message. Max message 1 MiB, chunk 64 KiB.
- **D4**: At-least-once transmission plus receiver dedup.
- **D5**: The app is the single owner of state. CLI/MCP are API clients; the API is localhost-only
  with a bearer token.
- **D6**: Streams are best-effort chunks plus a reliable final message with the same id.
- **D7**: The teleprompter uses Server-Sent Events: one-way, auto-reconnecting, and works in every
  phone browser with no app.
- **D8**: The pairing code authorises the peer link; the viewer key authorises the teleprompter.
  Both are random and stored in the user-only config.
