# Security Policy

## Reporting a Vulnerability

Report privately through [GitHub Security Advisories](https://github.com/lumina-rs/lumina-devtools/security/advisories/new) — the **Report a vulnerability** button on the Security tab. Please don't open a public issue for a security problem.

Include what you'd want if you were fixing it: what happens, the smallest input or sequence that triggers it, and what you think the impact is. A proof of concept helps and is never required.

This is a small project, so expect a person rather than a process: an acknowledgement within a few days, and an honest answer about severity and timing rather than a promised SLA. If a report turns out to be a plain bug, it moves to the public tracker with credit.

## What Counts

This crate opens a WebSocket server inside a running application and accepts commands that mutate it — it injects input, reads the widget tree, and captures frames. The server is meant for a developer's own machine. Treat as a vulnerability:

- **Anything that lets an unintended client reach it** — a bind address, default, or handshake that exposes the server beyond where the app author intended.
- **Anything a connected client can do beyond the documented protocol**, especially reaching the filesystem, the network, or the OS rather than the app.
- **A malformed message that panics or stalls the host app.** The server runs inside someone else's process and must never block the render thread or bring it down.
- **Screenshot or input paths that escape the app** — capture is the app's own swapchain readback and input is replayed through the app's event path, by design; anything that reaches OS automation instead crosses a boundary it shouldn't.

Reports that don't count: a developer deliberately exposing the port, and anything that requires already being able to run code as the user who started the app.

## Supported Versions

Pre-1.0 and unreleased. Fixes land on `main`; there are no maintained release branches to backport to.
