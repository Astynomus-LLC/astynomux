# Agent Multiplexer — Phase 0 Spec (DRAFT)

Status: draft for review. Nothing here is final until signed off. Decisions still open are marked OPEN.

## 1. What this is

A from-scratch agent multiplexer in Rust, in the shape of Herdr/Tern: run many coding agents at once, watch them, get their attention when they need you, from a desktop GUI app and from a phone.

Why build instead of fork: a from-scratch game engine was built in about a weekend by the same coding agent, so from-scratch is credible here too. Honest counterweight: a multiplexer fails in terminal edge cases you can't see in a demo, where the engine was verifiable by looking at it. Mitigation is the same trick as the engine: don't write the hard parts raw — lean on established crates (portable-pty, a VT parser, ratatui for chrome) and prove Phase 1 with an automated VT test suite plus a torture test, not just a demo.

Working model: the planning side writes the spec; a coding agent builds it in oh-my-pi goal mode; each phase is verified before the next starts. Same shape as the engine build.

## 2. The problem it solves (from 2026-11-30 research)

- Tern (Stencil, Rust terminal built around oh-my-pi) has the sleek native omp TUI, but no local-only mode: the "Share sessions" toggle does not stop the iOS app — phone on cellular with no VPN still connects after a full restart, and the daemon holds persistent TLS connections to Cloudflare IPs (Stencil's relay). The user does not want their traffic going through a relay they can't verify, and Stencil's docs do not state whether the relay is end-to-end encrypted.
- Herdr (herdr.dev, Apache-2.0) is the multi-agent shape this project takes — it watches panes, classifies agents working/blocked/idle/done via OSC 7501, surfaces an attention queue, needs no account — and its phone client is way more refined than Tern's omp TUI on mobile, which barely works. But native omp rendering can't be a Herdr plugin: plugin v1 panes render as terminal processes only, no native widget UI. Tern's native UI works via the Tern Surface Protocol (TSP), where the terminal draws omp's UI trees natively; omp's toolkit for that is `@oh-my-pi/pi-tui` / `@oh-my-pi/pi-wire` (MIT, public). Getting it in Herdr would need a core TSP implementation, not a plugin.
- So: build the Herdr-shaped multiplexer with TSP-native omp rendering built into the core from the start, plus a relay the user can self-host and verify, and an official hosted one for people who can't self-host.

## 3. Features

- **Parallel agents.** Every task gets its own agent, terminal, and Git worktree, so parallel agents don't overwrite each other. Sessions survive disconnects and reboots.
- **Worktree per agent.** Each agent works in its own worktree and branch, so two agents on the same repo don't step on each other's files.
- **Daemon plus clients.** The daemon owns sessions; the GUI app, the TUI, and the phone are clients that attach to it. Closing the laptop, closing the GUI, or switching to the phone never kills a running agent.
- **Universal ACP rendering (first).** The daemon drives every harness over the Agent Client Protocol and renders the conversation itself in one design across all of them — omp speaks ACP natively (`omp acp`), Claude Code and Codex through adapters, Gemini CLI natively. Text, tool calls, diffs, and permission prompts all render in the app's own look.
- **Native TSP rendering for oh-my-pi (after ACP).** omp's own UI renders natively in panes, model chip and pickers visible, falling back to terminal rows without TSP.
- **Kitty graphics and keyboard protocols in terminal panes.** Images render inline in panes and enhanced key input works the way it does in Kitty itself.
- **Agent awareness.** A normalized event model (working, waiting for input, done, blocked, error) fed by per-harness hook/event adapters for Claude Code, Codex, Pi / oh-my-pi, and OpenCode. Screen detection stays as the fallback.
- **Attention routing.** An agent needing input reaches the phone, and the user can answer from the phone.
- **Delivery: diffs, pull requests, review, CI.** Inspect diffs, create pull requests, and review changes in the task surface. CI status and review feedback show up next to the work, and agents fix failing CI and handle review comments.
- **Browser verification.** A built-in browser pane to verify the running app next to the agent, with device previews.
- **Provider handoffs.** Move a task from one agent runtime to another with the context carried forward.
- **Coordinator agents.** Long-lived planning agents that run crews of threads. Manager agents spawn helpers, check on them, message them, and wait for their reports. Agent-to-agent delegation and messaging.
- **Scheduled runs and automations.** Run tasks on a schedule or trigger them from events.
- **Remote access.** Direct SSH to any host, plus a relay (self-hosted or official hosted) for when there's no VPN.
- **Relay: end-to-end encrypted, documented, verifiable.** The relay only ever sees ciphertext. Metadata the relay can still see is named in the doc, not waved away.
- **Official hosted relay, same software.** Opt-in, no account, the exact same relay binary anyone can self-host — same version, same features, no hosted-only differences. Designed to handle thousands of concurrent connections on minimal hardware, and ships containerized so it can run in Kubernetes and scale horizontally.
- **Monetization: the official hosted relay.** The app, daemon, and relay software are free and open, self-hosting is free, and the hosted relay is the paid convenience. The fee is for the hosting, not for different software. Self-hosting stays first-class with no feature gap.
- **The core is always complete.** The core app ships the same for everyone, with or without any paid product. Paid products are separate plugins built on the plugin API, like an official enterprise plugin for team sync and login. Nothing paid is required to use the core, and nothing in the core is gated behind a payment.
- **Platform agnostic.** Any device except a phone can host sessions, and any device, including a phone, can be a client. Any client can connect to any host and control that host's agents, and the same machine can be both host and client. No device class is privileged.
- **0 telemetry, 0 accounts.** No code path phones home at all, not just a toggle. Update checks opt-in only.
- **Sleek, simple UI (strict requirement).** Clean sidebar, minimal chrome, fast, like Herdr's default. The wild layouts and mods are opt-in on top of a clean default, never the default itself.
- **Agent-reshapable UI.** Layouts as JSON, mods as scripts, themes, keys, and settings all live in one config folder, and the app writes its own live API reference for agents to read. You describe a change in plain English, your agent edits the files, and they hot-reload on save.
- **Agent state is data, layout is presentation.** The normalized agent-state model feeds whatever visualization the user wants — a kanban board, a plain status view, or something wild like Herdr's Pasture (agents as sheep) or Agent Traffic Control (agents as flights on a radar board). The base product ships a board and a plain view; the wild ones come from users and their agents.
- **Layouts and mods subscribe to the event API.** They learn about agent state through the daemon's event stream and never listen to harness hooks directly, so a layout works with every harness without knowing any of them.
- **Themes.** Built-in palettes plus per-color overrides, with light/dark auto-switch, client-side. A theme colors the frame (sidebar, tabs, borders, status dots), not what's inside the panes.
- **Gallery.** An auto-index of shared layouts and mods, in Herdr's shape. Mod permissions are explicit — exec and network access are permissions, not free — plus a validate-before-apply check and a fallback to the last working screen.
- **Full plugin API.** Renderer capability, commands and keybindings, event hooks, sidebar panels, custom pane types, status providers, themes and layouts. A plugin can add a whole workflow, not just draw something different.
- **One human-readable config file.**
- **Written in Rust.**

## 4. Architecture sketch (to lock in Phase 0)

- Language: Rust. Locked. (Wickfen, Herdr, Tern, and the crate ecosystem — portable-pty, VT parser, ratatui — are all Rust.)
- Platform model: any device except a phone can host the daemon and its sessions — desktop, laptop, mini PC, VPS, Raspberry Pi. Any device, including a phone, can be a client. Any client can connect to any host and control that host's agents, and the same machine can be both host and client. No device class is privileged.
- Daemon plus clients: the daemon owns sessions and runs wherever the user puts it; the GUI app, the TUI, and the phone are clients that attach to it. Closing the laptop, closing the GUI, or switching to the phone never kills a running agent. Sessions survive disconnects and reboots.
- Multiplexer core: PTY allocation, panes, layout, detach/reattach, scrollback, session persistence, agent-state classification from per-harness hook/event adapters feeding a normalized model (working/waiting for input/done/blocked/error), screen detection as fallback, provider handoffs that move a task between runtimes with context carried forward.
- ACP host: drive any ACP-speaking harness over JSON-RPC stdio — omp natively (`omp acp`), Claude Code and Codex through adapters, Gemini CLI natively — and render the conversation in the app's own design: text, tool calls, diffs, permission requests. One look across every harness. This is the first rendering path; TSP is the omp-native mode on top.
- TSP host (after ACP): parse omp's UI-tree frames (pi-tui/pi-wire), keep the retained tree, draw natively, route input, fall back to row rendering when there's no TSP.
- Plugin API: full extension surface — renderer capability, commands and keybindings, event hooks, sidebar panels, custom pane types, status providers, themes and layouts. Design this in Phase 0 — bolting new capabilities on later is painful. Paid products are built as plugins on this API, like an official enterprise plugin for team sync and login, so the API has to be deep enough to build team sync on — that is a Phase 0 design constraint, not an afterthought.
- Layouts and mods: layouts are plain JSON files that arrange the whole window; mods are scripts that add a panel, menu, or command to any layout. The app writes its own live API reference (an AGENTS.md equivalent) into the config folder on startup so an agent can read it and reshape the app in plain English. Edits hot-reload on save. Shipped layouts and mods are never edited in place — users clone them first, since shipped files get overwritten on update. Layouts and mods learn about agent state through the daemon's event API: they subscribe to the normalized event stream (working, waiting for input, done, blocked, error) and never listen to harness hooks directly. The daemon's adapters own the harness hooks; the plugin API owns distribution, so a layout works with every harness without knowing any of them.
- Themes and gallery: themes are built-in palettes plus per-color overrides, light/dark auto-switch, client-side. A gallery auto-indexes shared layouts and mods (Herdr's model: public repos tagged for it, indexed hourly). Mod permissions are a Phase 0 design decision — exec and network access are explicit permissions, not free — and the app validates a layout or mod before applying it, falling back to the last working screen on a broken edit.
- Delivery: diffs, pull requests, review state, and CI status live in the task surface. The app creates pull requests and shows CI and review feedback, and agents fix failing CI and handle review comments.
- Browser: a built-in browser pane for verifying the running app, with device previews, next to the agent's terminal and diff.
- Orchestration: coordinator agents plan work and run crews of threads; manager agents spawn helpers, check on them, message them, and wait for their reports; tasks can be scheduled or triggered by events.
- Remote: direct SSH plus a relay (E2EE, documented) that comes in two forms — self-hosted, and an official hosted one for people who can't self-host or use a VPN. Both see only ciphertext and neither needs an account; endpoints authenticate with keys. The official instance runs the exact same relay binary anyone can self-host — same version, same features. The relay is a dumb forwarder by design: it only ever sees ciphertext, stores nothing, and just routes opaque frames between endpoints, so it holds thousands of concurrent connections on minimal hardware. It ships as a container image, stateless where possible, so it can run in Kubernetes and scale horizontally. Relay design (crypto, key exchange, metadata, inter-instance routing for scaled deployments) is a Phase 0 decision. The relay lives in its own repo as its own binary; the main repo only carries the client-side integration.
- GUI app: the shell that wraps everything together — window, sidebar, pane grid, terminal panes, native TSP rendering, plugin surfaces. Framework choice is a Phase 0 decision — OPEN. Criteria: must host native TSP rendering and terminal panes, run on macOS, Windows, and Linux, and leave a real phone-client path open. The default layout is sleek and simple like Herdr's — clean sidebar, minimal chrome, fast — and the framework has to deliver that natively, not as a skin on top of a cluttered shell. Terminal panes support the Kitty graphics and keyboard protocols.
- Phone client: the phone is a client like any other — it connects to any host and controls that host's agents. Acceptance is opening it from the phone over the VPN and it just working, with attention routing included.

## 5. Phases and acceptance bars

- Phase 0 — Spec (us): this doc, locked. Decisions: name, crate choices, plugin API design, relay design, privacy constraints, GUI framework, mod permissions model.
- Phase 1 — Daemon core (builder): PTY, panes, layout, detach/reattach, scrollback, session persistence, provider handoffs, coordinator agents and agent-to-agent messaging, scheduled runs. Acceptance: automated VT test suite + torture test, not just a demo. A handoff moves a task between runtimes with context intact, and a coordinator agent spawns a helper and waits for its report. This phase proves from-scratch was the right call.
- Phase 2 — GUI shell (builder): native window, sidebar with live agent status, pane grid, terminal pane rendering against the daemon. Acceptance: open the app, start two agents in two panes, close the app, reopen it, and both agents are still there running. The default layout is sleek and simple — a first-time user sees a clean window, not a wall of panels — judged in review. Kitty graphics render inline in a terminal pane (the 1x1 red PNG test) and the Kitty keyboard protocol works. The task surface shows diffs, creates pull requests, and shows CI status, with a browser pane for verifying the running app.
- Phase 3 — Universal rendering (builder): ACP host first — drive every harness over ACP and render the conversation in the app's own design, one look across all of them. Acceptance: omp (`omp acp`), Claude Code, Codex, and Gemini CLI each render in the app's design in a pane, with text, tool calls, diffs, and permission prompts working. Then TSP host — native rendering for omp. Acceptance: omp renders natively in a pane, model chip and pickers visible, still works in a plain terminal.
- Phase 4 — Plugin API (builder): the full extension surface from §3/§4. Acceptance: two sample plugins ship with the build — one draws native UI in a pane, one adds a command plus a sidebar panel. Both install through the normal plugin path, no special casing. A sample layout (a kanban board driven by the agent-state model) and a sample mod ship with the build too, plus the agent-readable API reference the app writes on startup. A check command validates a layout or mod before it applies, and a broken edit falls back to the last working screen.
- Phase 5 — Remote (builder): direct SSH plus the relay, self-hosted and official-hosted. This phase is two repos: the relay itself lives in its own repo (the relay binary, container image, Kubernetes manifests), and the main repo gets the integration — the relay client and API wired into the daemon and the app. Acceptance: connect to a remote host over SSH and over the relay, with the relay seeing only ciphertext (verified, not asserted). The relay ships as a container image that runs in Kubernetes, and a load test holds thousands of concurrent connections on a minimal instance without degradation.
- Phase 6 — Phone (builder): client path and attention routing. Acceptance: open it from the phone over the VPN and it just works; an agent needing input reaches the phone.
- Phase 7 — Polish and ship: packaging, release.

Note: the GUI app is the shell that wraps everything together, so it lands as Phase 2, before the phone client. The daemon is host-agnostic: any non-phone device can host it.

## 6. How prompts get written (the deeper-not-bigger rule)

Before any phase prompt is written, answer four questions inside the prompt itself:

1. What would a top professional in this field do here that isn't being asked for?
2. What is the rawest material they would start from, instead of what has already been digested?
3. What specific methods and tools would they use?
4. What, other than the planners or the builder, would show the result is right?

Then the prompt asks for exactly that. The acceptance bars in §5 are the answer to question 4 for each phase: a VT test suite and torture test, a packet capture showing ciphertext, a load test holding thousands of connections, sample plugins installed through the normal path. One phase at a time; demo plus acceptance bar before the next phase starts. Never claim a hard part works untested — terminal edge cases, relay crypto, and phone attention routing all need a real test, stated in the prompt.

## 7. Open decisions

1. Name the thing?
2. GUI framework — pick from criteria in §4, or name one.
3. Relay crypto: any specific construction, or leave it to Phase 0 design with the E2EE + documented constraint fixed?

## 8. Non-goals (v1)

- No account system, no cloud backend, no telemetry. An official hosted relay exists as an option, but it is opt-in, needs no account, and only ever sees ciphertext — self-hosting stays the default, and the relay stores nothing.
- No model hosting. Models stay in the cloud via the harnesses.
- No vendor-hosted compute: agents run on the user's own machines; the relay is connectivity only, not compute.
- No teams or multi-user workspaces in v1 — single user only.
- No mobile host: a phone is a client, never a host.
- No mobile client beyond the Phase 6 phone path.
- No marketplace. Plugins install from a path or URL, no store in v1.
- No paid gating of the core: the core app is the same for everyone; paid products are separate plugins, never gates on the core.
