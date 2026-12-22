# Contributing to Lumina DevTools

We welcome contributions from humans, AI agents, and organizations alike. Lumina DevTools is a transport layer: it carries the inspector data that [Lumina](https://github.com/lumina-rs/lumina) already produces to external tools over WebSocket (native server or browser WASM reverse-connect) or an MCP server. It does not reimplement inspection, and a contribution that starts to is usually a Lumina change in disguise.

## Reporting Bugs and Requesting Features

You don't need a patch to contribute. Bugs, protocol gaps, and ideas for new tool integrations all belong in the [issue tracker](https://github.com/lumina-rs/lumina-devtools/issues). (Security vulnerabilities are the one exception — see [Reporting Vulnerabilities](#reporting-vulnerabilities).)

Most devtools bugs sit between two programs, so tell us about both sides:

- **Which frontend** — the `lumina-mcp` server and the agent driving it, Lumina Builder, or a raw WebSocket client (desktop or browser WASM reverse-connect).
- **The app** — which Lumina app or example, built with which devtools feature, and how it calls `drain_input` and `tick`.
- **What was sent and what came back.** The protocol is JSON; the messages around the failure, or the tool's log, usually pinpoint it.
- **OS and display server.** Screenshots and input replay are the parts that differ per platform, so say whether you were on Wayland (and which compositor), X11, macOS, or Windows.

Feature requests should describe what a tool needs to see or do in a running app. The need is more useful to us than a proposed message shape.

## Design Constraints

These hold for every change. If a feature can't be built within them, raise it in an issue before writing code.

- **Protocol types are transport-agnostic.** Everything in `protocol` is plain `serde` data — no I/O, no threads, no winit types. It is the contract between apps and tools, and it must serialize the same over native WebSocket, browser WASM reverse-connect, and MCP.
- **The render thread is never blocked.** The WebSocket server runs on a background thread and talks to the app through channels. A tool that disconnects mid-frame, or never reads its socket, must not stall the app.
- **Zero cost when unused.** Apps that don't depend on this crate pay nothing, and apps that do pay only for the features they enable. New dependencies are optional and gated behind the feature that needs them.
- **Interaction goes through the app, never the OS.** Input is injected in window-content coordinates and replayed through the app's own event path; window screenshots are the app's swapchain readback. This is why the MCP server works identically on Wayland, where window positions don't exist and synthetic input is compositor-dependent. Don't add a code path that needs the window's screen position or an OS automation API — full-screen capture is the one deliberate exception, and it degrades through a fallback chain rather than failing.

## Protocol Changes

The wire types are defined in Lumina (`src/tools/inspector_protocol.rs`) and re-exported here, so a new message or field is usually a two-repo change. Open the Lumina PR first and link it. Every protocol change also updates [`docs/protocol.md`](docs/protocol.md) with the message shape and an example, and adds a serde round-trip test. Additive changes are preferred: a tool built against last month's protocol should keep working.

## Code Standards

- **No unsafe code.** Nothing here needs it.
- **No panics in library paths.** `unwrap_used`, `expect_used`, `panic`, and `indexing_slicing` are denied in `Cargo.toml` (tests opt out via `clippy.toml`). The server runs inside someone else's app; a malformed message from a tool must be rejected with a reason, never unwrapped, and mutex locks recover cleanly via `PoisonError::into_inner`.
- **Comments explain why, not what.** Keep platform quirks and ordering invariants — the screenshot fallback chain and the input-replay limits are full of them — and drop narration.
- **No unused code** — delete it, don't comment it out.
- **Document public items.** The crate is consumed by tool authors who will only ever see the rustdoc.

## Before You Open a PR

Run what your change touches:

```bash
cargo test                                  # protocol, replay, and server tests
cargo test --features mcp                   # MCP server tests
cargo clippy --all-features --all-targets -- -D warnings
cargo fmt --check
RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --all-features
cargo check --no-default-features --features wasm-websocket,debug-overlay --target wasm32-unknown-unknown
```

The wasm check drops the default `websocket` feature on purpose: the native server has no place in a browser, and its dependencies don't build there.

For changes to input replay or screenshots, run the end-to-end test against a real app. Start any Lumina app built with the `devtools` feature, then:

```bash
LUMINA_LIVE_CLICK="Submit" LUMINA_LIVE_OUT=/tmp/shot.png \
    cargo test --features mcp --test live_app -- --ignored --nocapture
```

It prints the widget tree before and after the interaction and writes the app's own frame readback, so it verifies the whole path without an OS screenshot tool. Say in the PR which platform you ran it on.

Building requires a sibling checkout of `lumina` at `../lumina`.

You don't need to edit `CHANGELOG.md` in your PR (concurrent PRs conflict on it); summarize any user-visible change in your PR description and a maintainer will update `## [Unreleased]` on merge.

## Reporting Vulnerabilities

If you find a security issue, please report it privately via GitHub Security Advisories on the repository. Do not open a public issue for security vulnerabilities. The WebSocket server accepts commands that mutate a running app, so anything that lets an unintended client reach it counts.

## AI-assisted contributions

Using AI to write a patch is welcome here, and needs no apology or disclaimer in
the pull request — it is how most of this codebase was written. What does not
change: you own what you submit, you can explain why it works, and it meets the
same bar as everything else in this repo. A patch nobody can explain is the
problem, whatever wrote it.

## License

By contributing, you agree that your contributions will be dual-licensed under MIT and Apache 2.0, at the user's option.
