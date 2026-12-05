# Agent observation: live demo

[Unedited NDJSON from `astynomux-cli watch`](agent-demo.ndjson) on a private daemon, with one pane per run. These were the real harness executables on macOS arm64. The native runs used isolated harness homes and loopback-only **scripted model responses** to request deterministic tools. The model transport did not generate status events. The harness opened the permission/question, received its answer, resumed and ended the turn. No commercial model, account or external provider was used.

All four native runs produced **working → waiting_for_input → working → done**, with `confidence: "high"`. In each case `inspect` after completion returned the same last event as the watcher, including its timestamp. No native pane produced a screen event.

| Harness, session/pane | Evidence the watcher was observing |
|---|---|
| Claude Code 2.1.325, `1/2` | Synchronous command hooks. A real SDK `can_use_tool` request for a Write in the temporary workspace stopped the turn. Answering it through the pane allowed the write. `PostToolUse` and `Stop` followed. |
| Codex 0.172.0, `3/4` | The daemon followed a fresh file of the selected app-server thread's **unchanged native notifications**. Its `activeFlags` acquired `waitingOnApproval`, then cleared when the operator declined the command. `turn/completed` reported `completed`. This was not an inference from a tool's arguments or a historical rollout. |
| oh-my-pi 19.4.1, `5/6` | Main-agent extension callbacks. Its real `ask` TUI painted “Accept local test?” with yes/no controls. Answering yes completed the tool; the assistant's terminal stop ended the turn. |
| OpenCode 1.19.6, `7/8` | Session-scoped server-plugin events. Its TUI painted “Permission required” with **Allow once / Allow always / Reject** for `pwd`. Allow once produced a reply, then the terminal step finished. |
| Codex, **no hooks**, `9/10` | `source: "screen"`, `confidence: "low"`: **waiting_for_input → working → waiting_for_input**. The actual PTY showed `› Ask Codex to do anything`, then `Reconnecting... waiting for network (0s • esc to interrupt)` after submitting a prompt to an intentionally unavailable loopback provider. Escape returned to input. No successful model inference or `done` is claimed for this run. |

## Run it

1. `cargo build`, put `target/debug` on `PATH`, and start `astynomux-core` with a private data directory. Run `astynomux-cli watch` in a second terminal **before** creating a pane.
2. For interactive native sessions, use [Claude/Codex local wiring](claude-codex.md) or [Pi/OpenCode local wiring](pi-opencode.md). Use a local provider for an offline run. Request a harmless action that requires a decision (for example, an explicit `ask` in omp, or a manual permission for a temporary file). Attach and answer it. Provider text alone is not evidence that the harness actually opened a decision.
3. For the fallback, launch the configured Codex TUI with **no** `--adapter` and no command hooks. Start a turn and interrupt it from its real input UI. The CLI reports only grid signatures it recognizes, not a guess for every screen. Wrapped text, a different UI version/language, or a grid wider than 512 columns can yield no observation.
4. `cargo test -p astynomux-cli --test agent_events -- --nocapture` exercises the same daemon and CLI path without installed harnesses. It uses labeled native regression inputs and actual PTYs, not a model. It also covers contradictory screen cues, duplicate reports, partial log records, independent split-pane routes, late subscribers, retirement, respawn and restore. `cargo test` includes that and the earlier suites.

The tested Pi-family binary was **omp**, not a separately installed upstream `pi`. The loopback provider is test equipment, not a daemon dependency. The local socket and observation paths are platform-independent; this capture is not a Windows or Linux runtime test.
