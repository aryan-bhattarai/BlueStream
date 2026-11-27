# bluestream

A private text bridge between two computers over Bluetooth, for humans and AI agents.
Design and rationale: [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).

## Status

| Milestone | State |
|---|---|
| 1. Communication PoC (`bs-poc`, TCP + RFCOMM on Windows/Linux) | Code done; **needs the two-laptop test below** |
| 2. Functional messaging core (`bluestream-core`) | Done: 31 unit/property tests |
| 3–8 | Not started |

## Layout

```
crates/core       pure functional core: protocol, lifecycle, store, engine (no I/O)
crates/transport  imperative shell: TCP + Bluetooth RFCOMM byte links
crates/poc        milestone-1 chat that drives the core over a real link
docs/             architecture & decisions
```

## Build & test

```sh
cargo test --workspace      # core unit + property tests, transport parsing, TCP end-to-end
cargo build --release -p bluestream-poc   # -> target/release/bs-poc(.exe)
```

## Milestone 1: two-laptop validation

1. **Pair the laptops at the OS level.**
   - Windows: Settings → Bluetooth & devices → Add device.
   - Linux: `bluetoothctl` → `power on`, `discoverable on`, `pair <MAC>`, `trust <MAC>`.
2. **Find each machine's Bluetooth address.** The listener prints its own
   address when it starts. You can also check Windows Device Manager →
   Bluetooth adapter → Advanced, or run `bluetoothctl show` on Linux.
3. **Start a listener on one laptop and connect from the other.**

   | Listener on | Listener command | Client command |
   |---|---|---|
   | Windows | `bs-poc listen rfcomm` (picks a free channel and advertises it via SDP) | Windows: `bs-poc connect rfcomm:<A's MAC>`<br>Linux: `bs-poc connect rfcomm:<A's MAC>@<channel printed by A>` |
   | Linux | `bs-poc listen rfcomm` (fixed channel 22) | `bs-poc connect rfcomm:<A's MAC>@22` |
   | either, over LAN | `bs-poc listen tcp` | `bs-poc connect tcp:<A's IP>` |

4. **Exercise these cases and note the results:**
   - Type text on either side. The other side prints `>>> [id] <- sender: …`,
     and the sender sees `Delivered`.
   - Reply with `/reply <id> text`. Mark messages with `/read <id>` or
     `/done <id>`. The sender sees `Read` / `Processed`.
   - Multi-line and Unicode text: `line one\nline two — 你好 🚀`.
   - Reconnection: type `/drop`, turn Bluetooth off and on, or walk out of
     range. Messages typed while disconnected show `Queued` and are delivered
     after the automatic reconnect.
   - A dead link is detected within about 15 s by heartbeat timeout, even when
     the OS doesn't report it.

Report anything odd. Note your OS versions, the Bluetooth adapters, and the
first error line. The RFCOMM adapters are the only untested component.
