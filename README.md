<p align="center">
  <img src="docs/images/logo.svg" width="96" alt="OpenDive logo">
</p>

<h1 align="center">OpenDive</h1>

<p align="center">
  Say or type what you want. Your Windows PC does it.<br>
  A small desktop agent that sees your screen, clicks, types and scrolls for you.
</p>

<p align="center">
  Windows 10/11 &nbsp;·&nbsp; Rust + Tauri 2 &nbsp;·&nbsp; React + TypeScript &nbsp;·&nbsp; Claude via CLI or API
</p>

<p align="center">
  <img src="docs/images/hero.png" alt="OpenDive: the command bar, a live run, and settings">
</p>

---

## What it does

OpenDive lives in your system tray. Press **Ctrl+Space**, type or say a request, and it works on whatever app you have open.

- **Instant commands** like "scroll down", "next tab", "zoom in" or "press ctrl+t" run locally in about a millisecond. No model, no network, no key.
- **Anything else goes to a planner** (Claude). It writes one command per line, and each line runs the moment it is complete, so actions start while the model is still writing.
- **It reads your apps, not just pixels.** Through Windows UI Automation it lists the front window's buttons, fields and links by name, so the model says `click "Save"` instead of guessing coordinates. Clicks are exact, and the safety gate judges them by what they would press: a click on "Delete" or "Send" asks first, however it was aimed. Try `opendive elements`.
- **It can see your screen.** With screen access on, it takes a screenshot, clicks what it sees, looks again and checks the result.
- **A small fast model double-checks.** After each step it can ask "is the task done?" and stop early instead of planning another round.
- **Push-to-talk voice** with live text as you speak. Use the Windows built-in recognizer, or an **offline Whisper model** (tiny, base or small) that runs on your PC.
- **Safe by default.** Every command goes through a safety gate, risky ones ask first, and **Esc** stops everything.

## Use it from coding agents (MCP)

`opendive mcp` is a stdio MCP server, so Claude Code, Codex, Cursor or OpenCode can see and drive your PC. Run `opendive mcp --print-config` for a ready-to-paste client entry.

| Tool | What it does |
|---|---|
| `desktop_observe` | Screenshot plus an `observation_id` |
| `desktop_elements` | The front window's controls by name, with an `elements_id`. Then `click #7` or `click "Save"` in `desktop_act`: exact, no screenshot needed |
| `desktop_act` | One command (`click 640 360`, `type hi`, `press ctrl+t`). Clicks must name the latest `observation_id`, so a click can never land on a picture the model did not see |
| `session_status`, `session_stop`, `session_resume` | Stop everything at once and release held keys and buttons |

Risky steps (closing windows, deleting, destructive typed commands) are **not run** over MCP and cannot be confirmed over MCP. Only a person at the PC can approve them. Esc or moving the mouse stops the session.

## Check it works

```
opendive doctor [--json]   screen, input, planner, key, endpoint and microphone checks
opendive bench  [--json]   capture and command latency, p50 and p95
```

## Other models

Settings → Planner → **Other** runs the planner on OpenAI, DeepSeek, Gemini, Ollama (local, no key) or any OpenAI-compatible server. Keys come from `OPENAI_API_KEY`, `DEEPSEEK_API_KEY`, `GEMINI_API_KEY` or `OPENDIVE_PROVIDER_KEY`, or Windows Credential Manager.

## Screenshots

<table>
  <tr>
    <td align="center"><img src="docs/images/home-dark.png" width="280"><br><sub><b>Command bar</b><br>Drops down from the notch</sub></td>
    <td align="center"><img src="docs/images/instant-dark.png" width="280"><br><sub><b>Instant command</b><br>Runs locally, no model</sub></td>
    <td align="center"><img src="docs/images/plan-dark.png" width="280"><br><sub><b>Planner with vision</b><br>Looks, acts, then checks</sub></td>
  </tr>
  <tr>
    <td align="center"><img src="docs/images/listening-dark.png" width="280"><br><sub><b>Voice</b><br>Live text while you talk</sub></td>
    <td align="center"><img src="docs/images/confirm-dark.png" width="280"><br><sub><b>Confirm risky steps</b><br>Alt+F4, Ctrl+W and more</sub></td>
    <td align="center"><img src="docs/images/settings-dark.png" width="280"><br><sub><b>Settings</b><br>Backend, screen, voice, fast check</sub></td>
  </tr>
</table>

### The notch

OpenDive lives at the top of your screen as a small pill, like a notch. It shows what is happening (listening, the current step, done, error) and never takes keyboard focus while collapsed. Click it, press **Ctrl+Space**, or use the tray icon to drop the panel down. Drag the pill or the panel header to move it. Steps stay hidden until you open **Steps**.

<p align="center"><img src="docs/images/pill-states.png" width="420" alt="The collapsed pill: idle, listening, working, done"></p>

The mark changes with state: idle, listening, working, waiting, paused, error and done.

<p align="center"><img src="docs/images/states-dark.png" alt="The OpenDive mark in each state"></p>

## How it works

```
 you ──► Ctrl+Space ──► popover (React + TypeScript)
                              │  invoke / events
                              ▼
                     Rust core (Tauri 2)
   ┌──────────────┬───────────┴───────────┬────────────────┐
   │ instant.rs   │ plan.rs               │ voice.rs       │
   │ local phrase │ streams a model reply │ Windows speech │
   │ grammar      │ line by line          │ recognizer     │
   └──────┬───────┴─────┬─────────┬───────┴────────────────┘
          │             │         │
          │      capture.rs   decide.rs
          │      screenshot   fast yes/no check
          ▼             ▼
      safety.rs ──► input.rs ──► your apps
      gate          mouse + keys
```

1. **Instant path.** The phrase is matched against a small local grammar first. A match becomes a command immediately.
2. **Planner path.** Otherwise the phrase (plus a screenshot, if enabled) goes to Claude. The reply streams in; each complete line is parsed, checked by the safety gate and executed at once.
3. **Look, act, check.** If the model ends with `look`, OpenDive waits a moment, takes a fresh screenshot and goes again, for up to 6 rounds. Before each new round the fast model can answer "is the task already complete?" and end the run.

### One owner for every run

A single owner thread (`session.rs`) holds the state of a run. The UI, the hotkey, Esc and the planner only send it messages, so they cannot race.

- **States:** Ready, Running, Reviewing (waiting for your yes or no), Paused (you moved the mouse), Stopping. Every legal move is one pure function, `next`, covered by tests.
- **Generations:** each run has a number, and every event carries it, so a late event from an old run is dropped.
- **No loose threads:** each run is a thread the owner joins. It goes back to Ready only after the run has wound down and any held keys or buttons are released, even if the run panicked.
- **Newest wins:** starting a run while one is live stops the old one first.
- **Pause, not quit:** if you move the mouse mid-run, it pauses. Resume re-reads the screen and re-plans.

## Instant commands

These need no model, network or key.

| Say or type | What happens |
|---|---|
| `scroll down` / `scroll up 5` / `scroll down a lot` | Mouse wheel at the pointer (default 3 notches) |
| `scroll down two pages` / `half a page` | Page-sized scrolls |
| `again` / `a little more` / `another page` | Repeat the last scroll (within 15 s) |
| `next tab` / `previous tab` | Ctrl+Tab / Ctrl+Shift+Tab |
| `zoom in` / `zoom out` | Ctrl+= / Ctrl+- |
| `click` / `double click` / `right click` | At the current pointer |
| `press ctrl+shift+t` / `press win` / `hit enter` | Any key chord (`cmd` means Ctrl) |
| `type hello` / `type "any text, with punctuation"` | Types text into the focused field |
| `copy` · `cut` · `paste` · `select all` · `undo` · `redo` | Standard shortcuts, in any app |
| `reload` · `go back` · `go forward` · `new tab` · `find` | Browser shortcuts, **only when a browser is in front** |

Polite wrappers are ignored: "hey opendive, could you scroll down please" works. Long unquoted `type` text is treated as a task and sent to the planner instead.

## The planner

The model replies with one command per line:

| Command | Meaning |
|---|---|
| `open <app>` | Start-menu app name only (never a path) |
| `press <chord>` · `type "<text>"` · `scroll up\|down [N]` | As above |
| `click <x> <y>` · `double click <x> <y>` · `right click <x> <y>` · `move <x> <y>` | Pixels in the screenshot; mapped back to your real screen |
| `wait <ms>` | Up to 3000 |
| `look` | "Send me a fresh screenshot, I need to see the result" |
| `say <text>` / `done` | Stop, with a message or when finished |

**Backends** (Settings, Planner):

| Backend | Setup | Speed |
|---|---|---|
| **Claude CLI** (default) | Uses your existing Claude Code login. No key. | About 4–5 s to the first command (process start-up) |
| **Anthropic API** | Paste a key. It is stored in Windows Credential Manager. | Fastest: no start-up cost |

**Fast check model** (Settings): a small model answers "does the screenshot show the task is complete?". The default, **Auto**, uses [Jev](https://typesafe.ai/blog/introducing-system-one-models-and-jev) (TypeSafe AI) if you saved a key, else Anthropic (Haiku) if you saved a key, else your **Claude CLI** login, so it works with no extra key. You can also pick one directly, use a **Local** OpenAI-compatible vision model (Ollama, LM Studio), or turn it **Off**. It runs after each step and once more at the end, and the run reports *Verified* or *Could not confirm the task is complete*. It is advisory: if it fails or is unsure, the planner carries on.

## Safety

Every command passes through `safety.rs` before it runs.

| Rule | Examples |
|---|---|
| **Blocked** | Ctrl+Alt+Del, Ctrl+Shift+Esc; `open` with a path or a file type (`.exe`, `.bat`, `.ps1`, `.lnk`…); waits over 3 s; text over 500 characters |
| **Asks first** | Alt+F4, Ctrl+W, Win+R, Win+X, Shift+Delete |
| **Capped** | 6 rounds and 72 commands per run |
| **Always on** | **Esc** stops a run at any moment; the **Stop** button does the same; **Dry-run** mode shows what would happen and touches nothing |

## Privacy: what leaves your computer

| Feature | What is sent | Where |
|---|---|---|
| Instant commands | Nothing | Stays local |
| Planner (text) | Your request and the foreground app name | Claude (CLI or API) |
| Planner with **screen on** | Also a screenshot of your **main display**, every step | Claude |
| Fast check (Jev) | A screenshot and your request | TypeSafe AI API |
| Fast check (Anthropic) | A screenshot and your request | Anthropic API |
| Fast check (CLI) | A screenshot and your request | Anthropic, via your Claude login |
| Fast check (Local) | A screenshot and your request | Your own machine |
| Voice | Your speech while you talk | Microsoft's online speech service (Windows built-in) |

- Turn off **Let the model see my screen** in Settings to plan from your words only.
- Password fields are **not** masked in screenshots yet. Don't run it on a screen showing secrets with screen access on.
- Your API key is stored in Windows Credential Manager, never in a file. There is no telemetry.

## Install

**Requirements:** Windows 10 or 11 (WebView2 is built in), and one of: Claude Code installed and signed in, or an Anthropic API key.

### Build from source

You need [Rust](https://rustup.rs), [Node.js](https://nodejs.org) 20+ and the Visual Studio C++ build tools.

```powershell
npm install
npm run tauri dev        # run it
npm run tauri build      # build the installers
```

The installers appear in `src-tauri/target/release/bundle/` (`nsis/` for the `.exe` setup, `msi/` for the MSI). The first build downloads the NSIS and WiX tools from GitHub, so it needs a working internet connection.

### First run

1. Launch OpenDive. It appears in the system tray and opens the command bar. **Ctrl+Space** toggles it.
2. Click the gear. Pick **Claude CLI** (no key) or **Anthropic API** and paste a key.
3. Try `scroll down`, or `open notepad and type hello`.
4. For voice, turn on **Online speech recognition** in Windows Settings > Privacy & security > Speech, and allow microphone access for desktop apps. The error card has a button that opens the right page.

## Shortcuts

| Keys | Action |
|---|---|
| **Ctrl+Space** | Show or hide the command bar (falls back to Ctrl+Alt+Space if another app owns it) |
| **Ctrl+Shift+Space** | Push-to-talk: show the bar and listen; about 1.2 s of quiet ends the phrase and runs it |
| **Enter** | Run the typed request |
| **Esc** | Stop the current run |

## Modes

| Mode | Behaviour today |
|---|---|
| **Dry-run** | Shows each command it *would* run. Nothing is touched. |
| **Drive** | Controls the focused app with real mouse and keyboard input. |
| **Background** | Currently identical to Drive. True background input is not built yet. |

## Project layout

```
src/                     React + TypeScript UI
  App.tsx                command bar, run timeline, settings, confirm card
  components/Mark.tsx    the logo mark and its states
src-tauri/src/
  instant.rs             local phrase grammar
  plan.rs                streaming planner and the look-act-check loop
  safety.rs              the safety gate
  capture.rs             screen capture and coordinate mapping
  decide.rs              fast yes/no model (Anthropic or local)
  voice.rs               push-to-talk (Windows speech recognizer)
  input.rs               mouse, keyboard, app launch, foreground app
  settings.rs            settings file and Credential Manager key
scripts/screenshots.py   regenerates docs/images
```

## Development

```powershell
cd src-tauri
cargo test               # grammar, safety gate, planner parsing, decision model
cd ..
npx tsc --noEmit         # type-check the UI
```

Handy switches (set as environment variables before `npm run tauri dev`):

| Variable | Effect |
|---|---|
| `OPENDIVE_PIN=1` | The popover stays open when it loses focus (useful for screenshots) |
| `OPENDIVE_SELFTEST="open notepad"` | Runs the planner once in dry-run at start-up and prints every event to the console. Nothing is executed. |
| `OPENDIVE_VOICETEST=1` | Starts the speech recognizer once and prints its events |

**Screenshots.** The UI has a `?demo=<name>` mode (`instant`, `plan`, `confirm`, `settings`, `listening`, `error`, `states`) that renders sample data. With `npm run dev` running, `python scripts/screenshots.py` rebuilds every image in `docs/images`. It needs Edge and Pillow.

## Status and known limits

- **Works and tested:** the instant grammar, safety gate, planner line parsing, screen capture with coordinate mapping, and both fast-check paths (against mock servers). The Claude CLI planner was run end to end in dry-run, including with a screenshot.
- **Built but not yet exercised for real:** the Anthropic API planner (needs a key), voice recognition with actual speech, and a full multi-round run that clicks.
- **Main display only.** Other monitors are not captured.
- **No password-field masking** in screenshots yet.
- **Background mode** is a placeholder for Drive.
- Windows blocks synthetic input into elevated (admin) windows unless OpenDive runs as admin.
- Clicking small targets is limited by the model's accuracy. A larger model in Settings helps, at the cost of speed.

## Contributing

Issues and pull requests are welcome. See [CONTRIBUTING.md](CONTRIBUTING.md). To report a security problem, see [SECURITY.md](SECURITY.md).

## License

[MIT](LICENSE).

<!-- openbot-details -->
## Detailed overview

- **Main language:** Rust
- **Key dependencies:** @tauri-apps/api, react, react-dom
- **Last updated:** 2026-12-17
- **License:** MIT License

### Project structure

- `.github/`
- `.gitignore`
- `CONTRIBUTING.md`
- `LICENSE`
- `SECURITY.md`
- `app-icon.svg`
- `docs/`
- `index.html`
- `package-lock.json`
- `package.json`
- `public/`
- `scripts/`
- `src-tauri/`
- `src/`
- `tsconfig.json`
- `vite.config.ts`

### Getting started

```bash
npm install
npm run dev
```
