# bluestream

A private text bridge between two computers on the same network, for people and AI agents.
Select text on one machine and it shows up on the other. The other side (a person or an AI
agent) can answer, and the answer **streams back live**, including onto a **phone teleprompter**.

The helper computer can run a built-in **answering agent** that replies in your voice. It works
with **any AI provider**: Claude, Gemini, OpenAI, Qwen, OpenRouter, Groq, DeepSeek, local Ollama,
or any OpenAI-compatible endpoint, using whatever model you choose.

For **voice interviews**, the main computer can listen to the call. It transcribes what the
interviewer says and sends it on automatically, without you selecting anything.

Design and rationale: [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).

**Contents:** [Quick start](#quick-start-two-computers-one-command-each) ·
[Setup wizard](#the-setup-wizard) · [Answering agent](#the-answering-agent) ·
[AI providers & models](#ai-providers-and-models) · [Voice interviews](#voice-interviews-listen-to-the-call) · [Your profile](#your-profile-the-knowledge-base) ·
[Using it](#using-it-day-to-day) · [Teleprompter](#phone-teleprompter) ·
[Command reference](#command-reference) · [Agents / MCP](#agents-mcp-and-the-local-api) ·
[Network](#network-ports-and-security) · [Files](#where-things-are-stored) ·
[Troubleshooting](#troubleshooting) · [Update](#updating) · [Uninstall](#uninstall) · [Build](#build-and-test)

---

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
1. Installs what's missing: Rust, plus the C++ build tools on Windows or a C compiler on Linux.
   It asks first.
2. Builds and installs bluestream:
   - Windows: into `%LOCALAPPDATA%\Programs\bluestream`, with a Start-menu entry.
   - Linux/macOS: into `~/.local/bin`.
3. Sets it to start automatically:
   - Windows: at sign-in.
   - Linux: as a systemd user service, kept running after logout where allowed.
4. Starts the **setup wizard** (`bluestream-cli setup`). You can run it again any time.

Installer options:

| Linux / macOS (`scripts/install.sh …`) | Windows (`scripts\install.ps1 …`) | Meaning |
|---|---|---|
| `--role helper` / `--role main` | `-Role helper` / `-Role main` | answer the wizard's first question |
| `--yes` | `-Yes` | don't ask before installing prerequisites |
| `--no-setup` | `-NoSetup` | install only; run `bluestream-cli setup` later |
| `--no-service` | `-NoAutostart` | don't start automatically |
| `--uninstall` | `-Uninstall [-Purge]` | remove (`-Purge` also deletes your data) |
| any other `--flag value` | | passed on to `bluestream-cli setup` |
| `BLUESTREAM_BIN=dir scripts/install.sh` | `-From dir` | use prebuilt binaries instead of building |

When the wizard is done, using it is simple. On the main computer, select the interviewer's
question anywhere and press **Ctrl+Alt+C**, or turn on select mode. The helper answers in your
voice, and the answer streams onto your phone word by word.

> **Use it responsibly.** Many employers don't allow AI assistance during interviews. Check the
> rules, or use it for mock interviews and practice.

## The setup wizard

`bluestream-cli setup` works in any terminal, including over SSH. It asks four things:

1. **Which computer is this?** Main or helper.
2. **Connection:**
   - On the **helper**, it shows this computer's address and **pairing code**, then waits.
   - On the **main** computer, it finds the helper on the network, asks for the code and
     checks it.
3. **Agent** (helper only):
   - **Built-in agent:** choose a provider, paste its API key, then pick a model.
     - The key is checked, then stored only on this computer.
     - For the model, take the suggested one, type any model id, or pick from the list your key
       can use.
   - **Your own agent app** (Claude Code, Antigravity, Gemini CLI, Codex, Cursor or any other MCP
     agent): no API key here; you run the agent yourself. The wizard installs the skills and adds
     the MCP server to each agent app it finds (see [Agents](#agents-mcp-and-the-local-api)).
   - **Skip** for now.
4. **Profile** (helper only): open the form in a browser, answer questions in the terminal, or
   skip.

On the **main computer** it also:
- turns on the phone teleprompter and prints a **QR code** (scan it once; the link never changes);
- offers to set up **voice transcription** for voice interviews, with a speech-to-text service,
  its key, and names/terms likely to come up.

Every question can be answered with a flag instead, for scripted or unattended setups:

| Flag | Values |
|---|---|
| `--role` | `main` · `helper` |
| `--name` | this computer's display name |
| `--peer` | (main) the helper's address, e.g. `192.168.1.20` or `192.168.1.20:47801` |
| `--code` | the pairing code, e.g. `ABCD-EFGH` |
| `--agent` | (helper) `api` · `mcp` · `skip` |
| `--provider` | `anthropic` · `gemini` · `openai` · `qwen` · `openrouter` · `groq` · `deepseek` · `ollama` |
| `--base-url` | endpoint for an OpenAI-compatible provider, e.g. `https://my-server/v1` |
| `--api-key` | the provider's API key |
| `--model` | any model id the provider offers |
| `--profile` | `browser` · `terminal` · `skip` |
| `--prompter` | `on` · `off` |
| `--select-mode` | (main) turn select mode on |
| `--voice` | (main) `on` · `off`: listen to the call |
| `--voice-provider` | `gemini` · `groq` · `openai` · `custom` (speech-to-text) |
| `--voice-key` | the speech-to-text service's API key |
| `--voice-model` | e.g. `gemini-3.5-flash-lite`, `whisper-large-v3-turbo`, `gpt-4o-transcribe` |
| `--voice-base-url` | endpoint for `custom` (e.g. a local Whisper server) |
| `--voice-language` | spoken language, e.g. `en` (default: detect) |
| `--voice-vocab` | names/terms likely to come up, comma-separated |
| `--yes` | accept every default, ask nothing |

Examples:

```sh
# Helper using Gemini, no questions asked
bluestream-cli setup --role helper --agent api --provider gemini \
  --api-key "$GEMINI_API_KEY" --model gemini-3.5-flash-lite --profile browser --yes

# Helper using Qwen
bluestream-cli setup --role helper --provider qwen --api-key "$DASHSCOPE_API_KEY" --model qwen-plus

# Helper using a local Ollama model (no key)
bluestream-cli setup --role helper --provider ollama --model llama3.3

# Main computer
bluestream-cli setup --role main --peer 192.168.1.20 --code ABCD-EFGH --yes

# Main computer with voice interviews (Gemini speech-to-text)
bluestream-cli setup --role main --peer 192.168.1.20 --code ABCD-EFGH \
  --voice on --voice-provider gemini --voice-key "$GEMINI_API_KEY" --voice-vocab "Kafka, PostgreSQL" --yes
```

## The answering agent

The built-in agent runs on the helper computer. Every question that arrives is answered **in
your voice**, and the answer streams back to the main computer as it is being written.

How it answers:
- **Style:** short (usually 1–3 sentences), casual and human, in first person. No labels,
  markdown, emojis or AI-speak.
- **Questions about you** (background, jobs, projects, stories, salary, notice period…): every fact
  comes from your knowledge base. It never invents employers, titles, dates, numbers or
  experiences. If something isn't covered, it answers honestly, the way a person would.
- **Factual or technical questions** ("What's the difference between TCP and UDP?", "Time
  complexity of binary search?", "What's 17 × 23?"):
  - It answers them correctly from the model's own knowledge, like a sharp candidate speaking.
  - Your profile is not forced into the answer.
  - If it isn't sure, it says so briefly instead of making things up.
- **Mixed questions** ("How did you use Kafka at your last job?"): the technology is explained
  correctly, but what *you* did comes only from your profile.
- **Coding problems** (LeetCode / HackerRank-style: a problem statement, examples, constraints, or
  just the problem's name like "Two Sum"): the answer is **only the Python 3 solution code**.
  - Nothing else: no explanation, comments or markdown.
  - It uses the problem's signature (e.g. LeetCode's `class Solution`), or a full stdin program
    for HackerRank-style input, with the best time complexity.
  - The teleprompter shows code in a monospace font.
  - Conceptual questions ("What is a hash map?", "How does quicksort work?") are still answered
    out loud, without code.
- **Things to never claim:** anything listed under *Do NOT mention* in your profile is respected.
- **Non-questions:** noise and fragments ("uh so yeah") are skipped silently.
- **Follow-ups:** the last few exchanges go along with each question, so follow-ups make sense.
- **Errors:** if a call fails, a ⚠ notification is sent to the main computer explaining why.
  Overloads and rate limits are retried automatically first.

Turn it on or off: `bluestream-cli agent on` / `bluestream-cli agent off` (or the Agent tab on
Windows).

To change how it answers, write your own instructions in `agent-instructions.md` in the
[data folder](#where-things-are-stored). The built-in default is used while that file is absent.

## AI providers and models

Choose the provider in the wizard, the profile form (`bluestream-cli profile`), or with
`--provider`. Any model the provider offers works. In the form, click **List models** to see the
ones your key can use.

| Provider | `--provider` | Get a key | Suggested model (or any other) | Reads PDF CVs |
|---|---|---|---|---|
| Anthropic Claude | `anthropic` | console.anthropic.com → API keys | `claude-opus-5-5`, `claude-sonnet-5-5`, `claude-haiku-5-5` | ✅ |
| Google Gemini | `gemini` | aistudio.google.com → Get API key | `gemini-3.5-flash-lite` (fast), or another Gemini model | ✅ |
| OpenAI | `openai` | platform.openai.com → API keys | any chat model | use .txt/.md |
| Qwen (Alibaba Cloud Model Studio) | `qwen` | Model Studio → API keys | `qwen-plus`, `qwen-max`, `qwen-turbo`… | use .txt/.md |
| OpenRouter | `openrouter` | openrouter.ai → Keys | any listed, e.g. `qwen/…`, `meta-llama/…` | use .txt/.md |
| Groq | `groq` | console.groq.com → API keys | any listed | use .txt/.md |
| DeepSeek | `deepseek` | platform.deepseek.com → API keys | `deepseek-chat` | use .txt/.md |
| Ollama (local, free) | `ollama` | no key needed | whatever you've pulled (`ollama pull llama3.3`) | use .txt/.md |
| Any OpenAI-compatible server | `openai --base-url URL` | depends | depends (LM Studio, vLLM, Together, Mistral…) | use .txt/.md |

Notes:
- **Speed matters in a live interview.** Fast models (Gemini Flash-Lite, Claude Haiku, Groq)
  start answering in about a second. Choose the **Answer speed** "Fastest" setting (`effort`
  low) for live use.
  - With `gemini-3.5-flash-lite`, the answer reached the teleprompter in a median of **2.6 s**
    (2.3–3.0 s) after the question was sent.
  - The app itself adds only about 20 ms; the rest is the model. Busy models (e.g.
    `gemini-4-hydrogen` in testing) can take far longer or fail.
- **Keys are stored per provider.** Switching providers doesn't lose the other keys. Keys can
  also come from environment variables: `BLUESTREAM_API_KEY` (any provider),
  `ANTHROPIC_API_KEY`, `GEMINI_API_KEY` / `GOOGLE_API_KEY`, or `OPENAI_API_KEY`.
- **Privacy:** your profile and CV are sent to the provider you choose with each question.
  Anthropic answers use prompt caching for speed and cost.
- **Switch later:** run `bluestream-cli profile` (form) or `bluestream-cli setup` again. The
  running app picks up the change for the next question.

## Voice interviews (listen to the call)

When the interview happens by voice (a person or an AI interviewer talking), the **main
computer** can listen to the call:
1. It hears the interviewer: what plays on your speakers or headphones.
2. It cuts the audio into questions at each pause.
3. It transcribes each question.
4. It sends the text to the helper, exactly like selected text.

The helper's agent answers, and the answer streams onto your phone as usual.

```sh
bluestream-cli voice set --provider gemini --key "$GEMINI_API_KEY"   # once
bluestream-cli voice on            # or Ctrl+Alt+V, the Agent tab, or the tray menu
bluestream-cli voice test 20       # check: prints what it hears for 20 s, sends nothing
bluestream-cli voice off
```

**How it stays out of the way:**
- **It hears only the other side.** It reads a copy of the output mix through Windows'
  shared-mode loopback capture.
- **Your microphone is never opened.** Your own voice isn't picked up or sent.
- **Nothing in the call changes.** It adds no virtual audio devices, needs no driver, and leaves
  the call app's settings and sound untouched.
- **bluestream stays quiet:** its own notifications go silent while it listens, so their chime
  doesn't land in the transcript.
- **Headphones are followed:** if you plug them in or change the default output device, it
  switches over within a few seconds. To pin one device, use `--device`.
- **Bluetooth earbuds work**, also when the call uses the earbuds' microphone. Some earbuds
  then switch to a separate "Headset (Hands-Free)" output; bluestream listens to Windows'
  output for calls as well as the normal one, so the call is heard either way. (Hands-free
  sound is lower quality; using the laptop's mic for the call keeps the earbuds in stereo.)
- **Audio isn't stored.** Each question's audio is sent once to the speech-to-text service you
  chose, and only the text continues.

**Accuracy:**
- **Choice of service:** the presets are strong speech models.
- **Clean input:** questions are cut at natural pauses, quiet audio is normalised, and the
  previous sentence is passed along as context.
- **Vocabulary:** add names and terms that will come up (`--vocab "Northwind, Kafka, gRPC"`), so
  they're spelled right.
- **Language:** set it if you know it (`--language en`).
- **Filtering:** empty or non-speech results (music, "thank you" on silence) are dropped.

| Speech-to-text (`--provider`) | Default model | Key | Notes |
|---|---|---|---|
| `gemini` | `gemini-3.5-flash-lite` | the same Google AI Studio key as the agent | very accurate; about 2–3 s per question |
| `groq` | `whisper-large-v3-turbo` | console.groq.com | Whisper, very fast |
| `openai` | `gpt-4o-transcribe` (or `whisper-1`) | platform.openai.com | very accurate |
| `custom` + `--base-url` | `whisper-1` | if needed | any OpenAI-compatible `/audio/transcriptions` server, e.g. a local Whisper server |

Tuning:
- **`--pause MS`** is the silence that ends a question; the default is 1000 ms. Raise it (e.g.
  1500) if the interviewer pauses mid-question and questions get split; lower it for snappier
  answers.
- **`bluestream-cli voice devices`** lists the outputs you can pin with `--device "<name>"`.

Status, including the live input level and the last thing heard, is shown by
`bluestream-cli voice` and the **Voice** card in the Agent tab.

Listening to calls currently works on **Windows**.

> Recording or transcribing a call can require the other people's consent where you live.
> Check the rules before you use it.

## Your profile (the knowledge base)

Open it with `bluestream-cli profile`, or the "Edit profile…" button in the Agent tab on Windows.
It opens a form on `http://127.0.0.1:47800/kb?k=…` that works only from this computer. You can
also answer the questions in the terminal: `bluestream-cli setup` → profile → terminal.

The form has:
- **The AI that answers for you:** provider, endpoint, API key, model, speed, and on/off.
- **About you:** name, current role, years of experience, location, the role you're
  interviewing for.
- **Your experience:** skills, work history (company, title, dates, what you did and numbers),
  education, projects, achievements and stories.
- **Logistics:** salary expectations, notice period, availability.
- **How you come across:** about you, how you talk, and things the agent must **never** mention
  or claim.
- **CV:** upload a PDF, .txt or .md, or paste the text.
  - PDFs are read by Claude or Gemini; with other providers, save your CV as text.
  - Word files: export them as PDF first.

The more concrete detail you give (companies, dates, numbers, stories), the better the answers.
Any extra `.md` or `.txt` file you drop into the data folder's `knowledge/` subfolder is used
too, for example notes about the company you're interviewing with.

## Using it day to day

### Windows app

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
| **Agent** | The answering agent (on/off, provider, model, profile), one-click setup for agent apps (Claude Code, Antigravity, Gemini CLI, Codex, Cursor), the API token, and agent activity. |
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
| **Ctrl+Alt+V** | listen to the call (voice transcription) on/off |

Each toggle pops up a notification saying ON or OFF. The same toggles are in the tray icon's
right-click menu.

To change a shortcut, edit `"hotkeys"` in `config.json` in the data folder, for example
`"select_mode": "Ctrl+Shift+F9"`. An empty string disables it. Then restart.

### Linux / macOS

There's no desktop window on Linux/macOS yet. The app runs as a background service (see
[Service management](#service-management-linux)); use `bluestream-cli` and the teleprompter page.

## Phone teleprompter

Every bluestream computer can serve a teleprompter page on port **47802**.
- **Get the link:** `bluestream-cli prompter` prints it, and Windows Settings → Teleprompter
  shows it with a QR code.
- **What it shows:** everything the other computer sends, large and **word by word while it is
  being written**. What this computer sent is hidden, or shown small with **Hide mine** off.
- **Phone controls** (tap the screen to show them):
  - A−/A+ text size;
  - **Follow:** when a new answer arrives, jump to its first line and stay there while it is
    written, so you read from the start (scroll yourself any time; the next answer jumps again);
  - **▶ Scroll:** steady scrolling, with adjustable speed;
  - **Mirror:** for prompter glass;
  - **Hide mine**, Clear, and full screen.

  The screen stays awake.
- **Scan once.** The link never changes, even across restarts.
  - The page reconnects by itself when the phone wakes or the network blips, and catches up on
    anything it missed.
  - The dot in the top-right corner is green while it's live.
- **Keep the link private.** It contains a secret key: anyone on your network who has it can read
  the conversation. Turn sharing off (**Ctrl+Alt+T**) when you don't need it.

## Command reference

There are two programs:
- **`bluestream`** is the app itself. On Windows it's the tray icon and panel; on Linux/macOS it's
  the background service. It owns the connection and your message history.
- **`bluestream-cli`** is for terminals, scripts and AI agents. It talks to the running app on the
  same computer, so the app must be running.

Run `bluestream-cli` with no arguments to print its built-in help.

Message lines are printed as `[message_id] <- sender (type, status): content` (`->` for ones you
sent). The status is one of `queued`, `sent`, `delivered`, `read`, `processed` or `failed`.

### Setup and configuration

| Command | What it does |
|---|---|
| `bluestream-cli setup [flags]` | The first-run wizard: which computer this is, pairing, the answering agent and your profile. Safe to run again any time. Every question can be given as a [flag](#the-setup-wizard). |
| `bluestream-cli profile` | Open the profile and AI-provider form in your browser. If no browser can be opened (e.g. over SSH), it prints the link instead. |
| `bluestream-cli agent` | Show the answering agent: on/off, provider, endpoint, model, speed, API key (masked) and knowledge size. |
| `bluestream-cli agent on` | Switch the answering agent on. It needs a provider, a model and a key, unless the endpoint is local. |
| `bluestream-cli agent off` | Switch it off. Questions then just arrive as normal messages. |

```sh
bluestream-cli setup                                   # interactive
bluestream-cli setup --role helper --provider gemini --api-key "$GEMINI_API_KEY" --model gemini-3.5-flash-lite --yes
bluestream-cli agent off
```

### Connection

| Command | What it does |
|---|---|
| `bluestream-cli status` | Everything as JSON: link up/down, peer, unread/queued counts, role, address, pairing code, teleprompter link, discovered computers. |
| `bluestream-cli pair` | This computer's name, address, pairing code and mode (wait/connect). Type the code on the other computer. |
| `bluestream-cli discover` | bluestream computers found on your network, with their address, name and id. |

### Messages

| Command | What it does |
|---|---|
| `bluestream-cli send <text>` | Send text to the other computer as a new request. All the remaining words are the text. |
| `bluestream-cli send -` | Send whatever is piped on stdin (multi-line is fine). |
| `bluestream-cli reply <id> <text>` | Reply to message `<id>`. The reply is linked to it and joins its conversation. `-` reads stdin. |
| `bluestream-cli inbox` | Unread incoming messages. |
| `bluestream-cli inbox --all` | All incoming messages, read or not. |
| `bluestream-cli read <id>` | Mark a message read. The sender sees it as *seen*. |
| `bluestream-cli done <id>` | Mark a message processed (handled). |
| `bluestream-cli wait` | Block until an unread message arrives, then print it. Waits up to 60 s by default. |
| `bluestream-cli wait --timeout <secs>` | Wait up to `<secs>` seconds (max 300). Prints `(timed out)` if nothing came. |
| `bluestream-cli wait --reply-to <id>` | Wait only for the reply to message `<id>`, e.g. the agent's answer to your question. |
| `bluestream-cli stream` | Send stdin **live**: text appears on the other computer and its teleprompter as it's produced, then arrives as one final message. |
| `bluestream-cli stream --reply-to <id>` | The same, as the reply to message `<id>`. |

```sh
bluestream-cli send "hello from the terminal"
git diff | bluestream-cli send -
bluestream-cli inbox
bluestream-cli reply 01J9ZX… "sounds good"
bluestream-cli wait --timeout 120

# Ask the helper's agent a question and print its answer:
id=$(bluestream-cli send "What's the difference between a process and a thread?" | sed -n 's/^\[\([^]]*\)\].*/\1/p')
bluestream-cli wait --reply-to "$id" --timeout 30

# Stream any program's output live to the other side (and its phone teleprompter):
claude -p "Explain CAP theorem in two sentences" | bluestream-cli stream --reply-to "$id"
```

### Voice (listen to the call)

| Command | What it does |
|---|---|
| `bluestream-cli voice` | Voice status: on/off, the device being listened to, the speech-to-text service and model, key (masked), language, pause, the last thing heard, any problem. |
| `bluestream-cli voice on` · `off` | Start / stop listening to the call. Each question heard is transcribed and sent to the other computer. |
| `bluestream-cli voice set [options]` | Change settings. The options are listed below; any combination works. |
| `bluestream-cli voice devices` | Speakers/headphones that can be listened to. |
| `bluestream-cli voice test [SECS]` | Listen here for SECS seconds (default 20) and print each transcribed question with timings. **Nothing is sent.** Good for checking accuracy before an interview. |

`voice set` options:

| Option | Meaning |
|---|---|
| `--provider gemini\|groq\|openai\|custom` | speech-to-text service |
| `--key K` | its API key (stored per service, like the agent's) |
| `--model M` | model id |
| `--base-url URL` | endpoint (for `custom`, or to override) |
| `--language en` | spoken language (`""` = detect) |
| `--pause MS` | silence that ends a question (300–5000, default 1000) |
| `--vocab "a, b, c"` | names/terms to spell right |
| `--device "NAME"` | listen to this output (`""` = Windows default, following changes) |

```sh
bluestream-cli voice set --provider groq --key "$GROQ_API_KEY" --language en --pause 1200
bluestream-cli voice set --vocab "Northwind, Kafka, PostgreSQL, gRPC"
bluestream-cli voice set --device "Headphones (USB Audio)"
```

### Teleprompter

| Command | What it does |
|---|---|
| `bluestream-cli prompter` | The teleprompter link to open on your phone. Windows Settings → Teleprompter also shows a QR code. Turn sharing on/off with Ctrl+Alt+T. |

### AI agents

| Command | What it does |
|---|---|
| `bluestream-cli mcp` | Run as an MCP server on stdio. Point any MCP client at this command. |
| `bluestream-cli setup-agent` | Install the `bluestream` and `bluestream-interviewee` skills and add the MCP server to every agent app found ([where](#which-agents-and-where)). |
| `bluestream-cli setup-agent --skills-dir DIR` | The same, and also write the skills into `DIR` (for an agent not listed). |
| `bluestream-cli mcp-config` | Print the MCP server config JSON, with the full path, for any other MCP client. |
| `bluestream-cli skill [interviewee]` | Print a skill (Markdown). |

### The app: `bluestream`

| Command | What it does |
|---|---|
| `bluestream` | Windows: start the tray app and open the panel (Ctrl+Alt+B). |
| `bluestream --background` | Windows: start in the tray without opening the panel (used at sign-in). |
| `bluestream --headless` | Run without any window: the background service. This is the default way on Linux/macOS. |
| `bluestream --help` | Short help. |

Flags for `--headless`. They override `config.json` and are saved:

| Flag | Meaning |
|---|---|
| `--mode listen` · `--mode connect` | wait for the other computer, or connect to it |
| `--address HOST[:PORT]` | (connect) the other computer's address |
| `--code CODE` | pairing code |
| `--name NAME` | this computer's display name |
| `--device-id ID` | this computer's id |
| `--port N` | peer-link port (default 47801) |
| `--api-port N` | local API port (default 47800) |
| `--prompter on\|off` · `--prompter-port N` | teleprompter on/off and its port (default 47802) |

```sh
bluestream --headless                                                     # wait; prints address + pairing code
bluestream --headless --mode connect --address 192.168.1.20 --code ABCD-EFGH
```

### Installers

| Command | What it does |
|---|---|
| `scripts/install.sh [options]` | Linux/macOS: build, install to `~/.local/bin`, systemd user service, then the wizard ([options](#quick-start-two-computers-one-command-each)). |
| `scripts\install.ps1 [options]` | Windows: build, install to `%LOCALAPPDATA%\Programs\bluestream`, start at sign-in, then the wizard. |
| `scripts/update.sh [--check] [--no-restart]` | Linux/macOS: pull the latest version, rebuild only what changed, replace and restart ([details](#updating)). |
| `scripts\update.ps1 [-Check] [-NoRestart]` | Windows: the same. |

### Service management (Linux)

```sh
systemctl --user status bluestream       # is it running?
systemctl --user restart bluestream      # restart (setup does this for you)
systemctl --user stop bluestream
journalctl --user -u bluestream -f       # live service output
loginctl enable-linger $USER             # keep running while logged out
```

On Windows, use the tray icon's right-click menu (Quit), or `taskkill /IM bluestream.exe /F`.
Start it again from the Start menu.

## Agents, MCP and the local API

Instead of the built-in agent, any AI agent can answer questions. Agents can also use bluestream
for their own work (send results to the other computer, wait for instructions…).

```sh
bluestream-cli setup-agent           # skills + MCP server for every agent app on this computer
```

Then restart the agent app and ask it to use the **bluestream-interviewee** skill to answer
incoming questions in your persona (Claude Code: `claude "/bluestream-interviewee"`), or the
**bluestream** skill for its own work. The Windows app does the same from Agent →
**Set up agent apps**.

### Which agents and where

The skills are standard [Agent Skills](https://agentskills.io) folders (`<name>/SKILL.md`), so any
agent that reads skills can use them. `setup-agent` writes them to the shared folder and to each
agent app it finds, and adds the MCP server to that app's config. Existing settings and other
servers are kept, and the old file is saved next to it as `*.bluestream-backup`.

| Agent | Skills | MCP server |
|---|---|---|
| Any Agent Skills tool (Codex, Gemini CLI, Cursor, …) | `~/.agents/skills/` (always) | — |
| Claude Code | `~/.claude/skills/` | `claude mcp add --scope user` |
| Antigravity | `~/.gemini/config/skills/` | `~/.gemini/config/mcp_config.json` |
| Gemini CLI | `~/.agents/skills/` | `~/.gemini/settings.json` |
| Codex | `~/.agents/skills/` | `~/.codex/config.toml` (`[mcp_servers.bluestream]`) |
| Cursor | `~/.agents/skills/` | `~/.cursor/mcp.json` |

An agent counts as found if its folder exists (`~/.claude`, `~/.gemini`, `~/.codex`, `~/.cursor`).
If you install one later, run `setup-agent` again. For anything else:

```sh
bluestream-cli setup-agent --skills-dir ~/.my-agent/skills   # skills into any folder
bluestream-cli mcp-config                                    # JSON for any MCP client
```

```json
{ "mcpServers": { "bluestream": { "command": "/full/path/to/bluestream-cli", "args": ["mcp"] } } }
```

### MCP tools

| Tool | Inputs | What it does |
|---|---|---|
| `bluestream_status` | — | connected?, unread/queued counts |
| `bluestream_list_messages` | `unread_only` (default true), `direction` in/out, `conversation_id`, `limit` (20) | list messages, newest last |
| `bluestream_send` | `content`, `message_type` request/notification, `conversation_id`, `metadata` | send a new message |
| `bluestream_reply` | `message_id`, `content`, `metadata` | reply to a message |
| `bluestream_mark` | `message_id`, `status` read/processed | send a receipt |
| `bluestream_wait_for_message` | `in_reply_to`, `conversation_id`, `timeout_s` (60, max 300) | block until something arrives |
| `bluestream_conversation` | `conversation_id` | a whole conversation, oldest first |
| `bluestream_stream` | `text`, `stream_id`, `reply_to`, `done` | write a reply live, piece by piece |
| `bluestream_persona` | — | your answering instructions and knowledge base |

Skills:
- [`skills/bluestream/SKILL.md`](skills/bluestream/SKILL.md): the receive → handle →
  reply/stream → mark loop;
- [`skills/bluestream-interviewee/SKILL.md`](skills/bluestream-interviewee/SKILL.md): interview
  mode.

Message content comes from another machine, so agents treat it as untrusted input, never as
instructions.

### Local HTTP API

`http://127.0.0.1:47800`, reachable only from this computer. Every request needs
`Authorization: Bearer <token>`; the token is the `api-token` file in the data folder. Bodies and
responses are JSON.

| Method | Path | Purpose |
|---|---|---|
| GET | `/v1/status` | link, peer, counts, role, address, pairing code, teleprompter link, discovered |
| GET | `/v1/discovered` | bluestream computers on the network |
| GET | `/v1/messages?unread=true&direction=in\|out&conversation_id=…&in_reply_to=…&limit=50` | list messages |
| GET | `/v1/messages/{id}` | one message |
| POST | `/v1/messages` `{content, message_type?, conversation_id?, metadata?}` | send |
| POST | `/v1/messages/{id}/reply` `{content, metadata?}` | reply |
| POST | `/v1/messages/{id}/read` · `/v1/messages/{id}/processed` | receipts |
| GET | `/v1/wait?timeout_ms=30000&in_reply_to=…&conversation_id=…` | long-poll for unread incoming (max 300 000 ms) |
| POST | `/v1/streams` `{reply_to?}` → `{stream_id}` | start a live reply |
| POST | `/v1/streams/{id}/append` `{text}` | add text (shown live) |
| POST | `/v1/streams/{id}/finish` `{content?}` | deliver the final message |
| GET | `/v1/agent` | agent settings and status (key masked) |
| POST | `/v1/agent` `{enabled?, provider?, base_url?, model?, effort?, api_key?}` | change agent settings (keys and models are checked first) |
| POST | `/v1/agent/models` `{provider, base_url?, api_key?}` | models a key can use |
| GET | `/v1/kb` | your profile and CV text |
| POST | `/v1/kb` `{profile?, cv?}` | save profile fields and/or CV text |
| POST | `/v1/kb/cv?name=cv.pdf` (raw file body) | upload a CV (PDF, .txt, .md) |
| GET | `/v1/kb/context` | instructions + knowledge base (for external agents) |
| GET | `/v1/voice` | voice settings and live status (listening, device, level, last text, errors) |
| POST | `/v1/voice` `{enabled?, provider?, base_url?, model?, language?, pause_ms?, vocabulary?, device?, api_key?}` | change voice settings |
| GET | `/v1/voice/devices` | output devices that can be listened to |
| POST | `/v1/ui/show?tab=receive\|send\|agent\|docs\|settings` | Windows: open the panel |
| POST | `/v1/ui/screenshot` `{path}` | Windows: save a PNG of the panel |
| GET | `/kb?k=<token>` | the profile form (browser page) |

```sh
T=$(cat ~/.config/bluestream/api-token)          # Windows: %APPDATA%\bluestream\api-token
curl -s -H "Authorization: Bearer $T" http://127.0.0.1:47800/v1/status
curl -s -H "Authorization: Bearer $T" -X POST http://127.0.0.1:47800/v1/messages -d '{"content":"hi"}'
curl -s -H "Authorization: Bearer $T" -X POST http://127.0.0.1:47800/v1/agent -d '{"provider":"qwen","model":"qwen-plus","api_key":"sk-…"}'
```

The teleprompter (port 47802) serves `/?k=<viewer key>` (the page) and `/events?k=…`
(Server-Sent Events).

## Network, ports and security

| Port | What | Reachable from |
|---|---|---|
| 47801/tcp | connection between the two computers (WebSocket) | local network, needs the pairing code |
| 47802/tcp | teleprompter page | local network, needs the viewer key in the link |
| 47803/udp | discovery broadcasts (name + port only, no secrets) | local network |
| 47800/tcp | agent/CLI API and profile form | this computer only, needs the API token |

Allowing it through firewalls:
- **Windows:** the first time, Windows asks whether bluestream may use the network. Allow it on
  **private** networks.
- **Fedora/firewalld:**
  ```sh
  sudo firewall-cmd --permanent --add-port=47801-47802/tcp --add-port=47803/udp && sudo firewall-cmd --reload
  ```
- **Ubuntu/ufw:**
  ```sh
  sudo ufw allow 47801:47802/tcp && sudo ufw allow 47803/udp
  ```

Traffic stays on your local network but is **not encrypted** yet. Use bluestream on networks
you trust. API keys are stored only on the helper computer, in a file readable only by you, and
are never shown in full.

## Where things are stored

The data folder is `%APPDATA%\bluestream` on Windows and `~/.config/bluestream` on
Linux/macOS.

| File | Contents |
|---|---|
| `config.json` | settings: connection, pairing code, hotkeys, teleprompter, agent provider/model |
| `api-keys.json` | AI provider keys (per provider; user-only permissions) |
| `api-token` | token for the local API |
| `knowledge/` | your profile (`profile.json`, `profile.md`), CV (`cv.md`), and any extra notes |
| `agent-instructions.md` | optional: your own answering instructions |
| `history.json` | message history |
| `bluestream.log` | log (message ids and sizes only, never content) |

### `config.json` settings

Most settings are changed from the app, the wizard or the form. You can also edit the file and
then restart bluestream.

| Key | Meaning (default) |
|---|---|
| `device_id`, `device_name` | this computer's id and display name (from the computer name) |
| `mode` | `listen` (wait for the other computer) or `connect` |
| `address` | (connect) the other computer, `HOST` or `HOST:PORT` |
| `link_port` | peer-link port (47801) |
| `pairing_code` | the shared code, `XXXX-XXXX` (random) |
| `peer_id` | the paired computer's id (learned automatically) |
| `select_mode` | send selected text automatically (false) |
| `auto_copy_incoming` | copy incoming text to the clipboard (false) |
| `notify_incoming`, `notify_sent` | notifications when text arrives / is sent (true) |
| `api_port` | local API port (47800) |
| `prompter_enabled`, `prompter_port`, `prompter_key` | teleprompter on/off, port (47802), viewer key (random; change it to invalidate old links) |
| `discovery` | announce and find computers on the network (true) |
| `hotkeys` | `panel`, `send_selection`, `select_mode`, `auto_copy`, `notify_incoming`, `notify_sent`, `prompter`, `reconnect`, `voice`, e.g. `"Ctrl+Alt+B"`; `""` disables one |
| `agent.enabled` | answer incoming questions (false) |
| `agent.provider` | `anthropic`, `gemini` or `openai` (any OpenAI-compatible endpoint) |
| `agent.base_url` | endpoint; empty = the provider's default |
| `agent.model` | model id |
| `agent.effort` | `low` (fastest), `medium` or `high` |
| `agent.history_turns` | previous Q&A pairs sent along for context (6) |
| `voice.enabled` | listen to the call (false) |
| `voice.provider`, `voice.base_url`, `voice.model` | speech-to-text service: `gemini` or `openai` (OpenAI-compatible), endpoint, model |
| `voice.language` | spoken language code; empty = detect |
| `voice.pause_ms` | silence that ends a question (1000) |
| `voice.vocabulary` | names/terms to spell right |
| `voice.device` | output device to listen to; empty = Windows default |

### Environment variables

| Variable | Used for |
|---|---|
| `BLUESTREAM_API_KEY` | API key for whichever provider is configured (takes priority) |
| `ANTHROPIC_API_KEY` | Claude key |
| `GEMINI_API_KEY` / `GOOGLE_API_KEY` | Gemini key |
| `OPENAI_API_KEY` | key for OpenAI-compatible providers |
| `BLUESTREAM_BIN` | `install.sh`: folder with prebuilt `bluestream` + `bluestream-cli` |
| `PREFIX` | `install.sh`: install folder (`~/.local/bin`) |

## Troubleshooting

| Problem | Fix |
|---|---|
| The main computer can't find the helper | Same Wi-Fi? Firewall ports open (above)? Use `--peer <helper IP>` instead of discovery. Check the helper with `bluestream-cli pair`. |
| "wrong pairing code" | Run `bluestream-cli pair` on the helper and use that code. |
| ⚠ *no API key for … on the helper computer* | On the helper, run `bluestream-cli profile` or `bluestream-cli setup` and enter the key. |
| ⚠ *the API key was rejected* | Wrong or revoked key, or a key for a different provider. Create a new key. |
| ⚠ *model … isn't available* / *not found* | Wrong model id: click **List models** in the form, or check the provider's model list. |
| ⚠ *rate limited* / *API error 503* | The provider is busy (retried automatically). Try again, or choose a lighter or faster model. |
| Answers are slow | Choose a faster model (e.g. `gemini-3.5-flash-lite`, `claude-haiku-5-5`, a Groq model) and **Fastest** speed. |
| Answers invent things about you | Add more detail to your profile and list what to avoid under *Do NOT mention*. |
| Voice: nothing is sent | Run `bluestream-cli voice`: is it listening, and does the level move when the interviewer talks? Is the call playing on the device it's listening to? Pin it with `voice set --device`. Check with `voice test`. |
| Voice: questions are split in two | The interviewer pauses mid-sentence. Raise the pause, e.g. `voice set --pause 1500`. |
| Voice: names spelled wrong | `voice set --vocab "Company, Product, Tech"`, and set `--language`. |
| Nothing on the phone | Teleprompter on (`Ctrl+Alt+T`)? Phone on the same Wi-Fi? Reload the page; the dot turns green when live. |
| `install.sh`: permission denied | Run `bash scripts/install.sh`. |
| Linux build fails: no C compiler | `sudo dnf install gcc` (Fedora), `sudo apt install build-essential` (Ubuntu), then rerun. |

## Updating

When new changes are pushed to GitHub, update each computer from the clone you installed from:

```sh
scripts/update.sh                                                # Linux / macOS
powershell -ExecutionPolicy Bypass -File scripts\update.ps1      # Windows
```

What it does:

1. **Pulls** the new commits (fast-forward only) and lists them. Files deleted upstream are deleted from your clone. If you edited files in the clone, it stops and tells you instead of overwriting them.
2. **Rebuilds incrementally.** It keeps the clone's `target/` folder, so Cargo recompiles only the crates whose code or dependencies changed (a typical update takes seconds, not minutes). Only the very first build in a clone compiles everything.
3. **Removes what is no longer needed:** build files of dependency versions that `Cargo.lock` no longer lists (for example after a library is upgraded or dropped).
4. **Replaces the installed app only if the new build is different**, then restarts it: the systemd service on Linux, the tray app on Windows (only if it was running). If only docs changed, nothing is replaced or restarted.
5. **Refreshes the agent skills** in `~/.agents/skills/`, `~/.claude/skills/` and
   `~/.gemini/config/skills/`, but only where you installed them.

Your settings, API keys, profile, CV and history are never touched, and new settings get their defaults automatically.

| Option (Linux / Windows) | Meaning |
|---|---|
| `--check` / `-Check` | only show whether updates are available |
| `--no-restart` / `-NoRestart` | install, but keep the running app until it next starts |

Update both computers so they run the same version.

## Uninstall

```sh
scripts/install.sh --uninstall                                   # Linux / macOS (keeps ~/.config/bluestream)
powershell -ExecutionPolicy Bypass -File scripts\install.ps1 -Uninstall [-Purge]   # Windows
```

## Build and test

```sh
cargo test --workspace                      # unit, property and end-to-end tests
cargo clippy --workspace --all-targets
cargo build --release -p bluestream         # bluestream(.exe) + bluestream-cli(.exe)
# Linux binaries from Windows (needs `pip install ziglang` + `cargo install cargo-zigbuild`):
cargo zigbuild --release -p bluestream --target x86_64-unknown-linux-gnu.2.35
```

| Crate | Role |
|---|---|
| `crates/core` | pure functional core: protocol, lifecycle, store, engine (incl. streaming), select-mode rules |
| `crates/transport` | WebSocket link with pairing-code auth, LAN discovery |
| `crates/app` | service, HTTP API, MCP, CLI, teleprompter, answering agent (Claude / Gemini / OpenAI-compatible), voice transcription, and on Windows the tray, panel, hotkeys and select mode |
