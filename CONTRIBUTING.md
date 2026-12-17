# Contributing to OpenDive

Thanks for helping. This is a small project, so the process is light.

## Set up

You need Windows 10/11, [Rust](https://rustup.rs), [Node.js](https://nodejs.org) 20+ and the Visual Studio C++ build tools.

```powershell
npm install
npm run tauri dev
```

## Before you open a pull request

```powershell
npx tsc --noEmit            # UI type-check
cd src-tauri
cargo test                  # grammar, safety gate, planner parsing, decision model
cargo clippy                # optional, but appreciated
```

Please also:

- Keep changes focused. One idea per pull request.
- Add a test when you change the instant grammar (`instant.rs`), the safety gate (`safety.rs`) or planner line parsing (`plan.rs`). They are plain unit tests and easy to extend.
- If you change the UI, attach a screenshot. `python scripts/screenshots.py` regenerates the README images.

## Testing without clicking things

You rarely need to drive the real UI. These switches help:

| Variable | Effect |
|---|---|
| `OPENDIVE_SELFTEST="open notepad"` | Runs the planner once in dry-run and prints every event. Nothing is executed. |
| `OPENDIVE_VOICETEST=1` | Starts the speech recognizer once and prints its events. |
| `OPENDIVE_PIN=1` | Keeps the popover open when it loses focus. |

## Safety changes need extra care

OpenDive moves your mouse and presses keys on behalf of a model. Anything that touches `safety.rs`, `input.rs`, or what the planner is allowed to run should come with a test and a note on what could go wrong. Loosening a rule needs a clear reason.

## Good first issues

- A single-instance guard that focuses the running copy instead of failing to start.
- Masking password fields in screenshots before they are sent.
- Capturing a chosen monitor, not only the main display.
- A real Background mode.

## Conduct

Be kind and assume good faith. Harassment is not tolerated.
