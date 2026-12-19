# AGENTS.md

Instructions for coding agents (Claude Code, Codex, Copilot, Cursor and others) working on this
repository. Humans: see [CONTRIBUTING.md](CONTRIBUTING.md); the rules are the same.

## What this is

A tray app (Rust, eframe/egui) that runs `claude -p "/usage"` on an interval, parses the session
reset time, and sends one small prompt when the window resets, so a new 5-hour session starts.

## Layout

- `src/usage_parser.rs`: parses `/usage` output. Pure, unit-tested; the best place to start.
- `src/scheduler.rs`: background thread (check, countdown, trigger). Talks to the UI over `mpsc`.
- `src/claude_runner.rs`: runs the Claude CLI (hidden console on Windows).
- `src/app.rs`: egui UI and tray icon. Never blocks on a CLI call.
- `src/config.rs`: `config.json` and Claude CLI auto-detection.
- `src/startup.rs`: launch at login (Windows Run key, macOS LaunchAgent).
- `src/updater.rs`: self-update from GitHub Releases.

## Checks

```bash
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test
```

## Rules

- Do not run the real `claude` CLI from tests; feed recorded output text to the parser instead.
- Claude CLI calls go through `claude_runner.rs`, which hides the console on Windows.
- Do not block the UI thread.
- Do not change the release asset names that `updater.rs` looks for without saying why in the PR:
  existing installs update from them.
- English in code, comments, UI text, commits and PRs.

## Pull requests

- One issue per PR; write `Closes #N`.
- Say in one line which parts an AI tool wrote. The author must be able to explain every line.
- Say which OS you ran it on.
