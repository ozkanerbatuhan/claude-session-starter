# Contributing

Thanks for taking a look. This is a small native app (Rust, egui, one binary), so most changes
stay inside one file under `src/`.

## Getting set up

```bash
git clone https://github.com/ozkanerbatuhan/claude-session-starter
cd claude-session-starter
cargo build
cargo test
```

You need stable Rust. To try the app end to end you also need the Claude CLI installed and
logged in; the parser and scheduler tests do not.

## Before opening a pull request

```bash
cargo fmt --all
cargo clippy --all-targets -- -D warnings
cargo test
```

CI builds and tests on Windows and macOS.

## House rules

- **The UI never blocks.** CLI calls run on the scheduler thread; the UI talks to it over `mpsc`
  channels. Do not call `claude` from `app.rs`.
- **No console windows.** Claude CLI calls go through `claude_runner.rs`, which hides the
  console on Windows.
- **Parsing is tested.** A new `/usage` output format gets a test in `usage_parser.rs` with the
  real text the CLI printed.
- **Stay small.** The binary is ~7 MB and uses ~10-15 MB RAM. Say in the PR if a change adds a
  dependency or grows either noticeably.
- English in code, comments, UI text and commits.

## AI-assisted contributions

AI tools are welcome. Two conditions:

1. You have read and understood every line you submit, and you can explain it in review.
2. The pull request says which parts an AI tool wrote or changed, in one line.

## Reporting a bug

Include your OS and version, the app version (Settings), the Claude CLI version
(`claude --version`), and the relevant lines from `app.log` (see "Data files" in the README).
