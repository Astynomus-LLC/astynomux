# Sidebar and attention queue

![A working agent rises to Needs you, opens in its own tab, accepts an answer, and returns to Sessions](sidebar-demo.gif)

Five captures of the same macOS window, in order. [Unedited `astynomux-cli watch` output](sidebar-watch.ndjson) from a second connection to the same daemon.

## What happened

Two interactive `omp` 19.4.1 agents used the native `pi` adapter and a local llama.cpp / Qwen2.5-3B model. A loopback gate held model requests long enough to photograph each state; it did not generate answers, hooks or daemon events. The harnesses had private homes and OS restrictions on off-host traffic. AppKit sent clicks and keystrokes to the shipping GPUI window; ScreenCaptureKit captured that window only.

| Observation | Sidebar and input destination |
|---|---|
| The CLI's initial snapshot contained `ledger` (session 1, pane 2) working. `release-review` (5/6) then started working. | `ledger`, then `release-review`, both `pi · working`. The unclassified `notes` shell came last. Clicking `notes` and typing `echo alpha` produced `alpha` in 3/4, not in `ledger`. |
| The review agent opened its real **Approve the release notes?** dialog. CLI: `working → waiting_for_input`, `source: pi`, `confidence: high`. | `release-review` moved above `ledger` under **Needs you**. The current tab stayed on `ledger`; the transition didn't steal focus. |
| Clicked the attention row once, without clicking the terminal. | A new `release-review` tab opened with **Pane 6** selected. `inspect 5` still named **7**, the right sibling, as daemon focus. |
| Pressed `y`, then Enter. CLI: `waiting_for_input → working → done`. | The question showed **Yes**, the row immediately returned below `ledger`, then changed to `pi · done`. The agent answered “The user has approved the release notes.” Pane 7 still showed only its two original lines. |
| Selected pane 7, switched to `ledger`, then clicked the ordinary, done `release-review` row. | The existing tab returned to **Pane 6**, not its previous local selection. Text typed into the composer appeared only in pane 6. |

The CLI's last event was `ledger` finishing its own turn. **Done** means a turn ended, not that the model's answer was correct. Separately, native regression records in a real `ingest` PTY showed `pi · idle` before classification, then `blocked` and `error` with no **Needs you** heading. Killing that session removed its row.

On [Ubuntu arm64/X11](sidebar-linux.png), the ordinary desktop binary opened under Xvfb. Clicking a screen-observed waiting row and typing `linux-pane-answer` delivered that text to pane 4 while daemon focus remained pane 5; the sidebar and CLI then showed `done`. Ctrl-Shift-O, Down, Enter returned keyboard input to the workshop shell. Windows x86-64 GUI, daemon and CLI cross-built for `x86_64-pc-windows-gnullvm`; no Windows window or Wayland runtime was tested.

## Repeat without a model or account (macOS / Linux, Bash)

This small interactive PTY fixture uses the daemon's **screen** adapter. It exercises the same UI and focus path, not model inference. For the native harness route above, use the [interactive omp hook](pi-opencode.md#interactive-omp-1941) and a local provider.

```bash
cargo build
bin="$PWD/target/debug"
d=$(mktemp -d /tmp/ax-sidebar.XXXXXXXX)
printf "data_dir='data'\nsocket_path='ipc/s'\n" > "$d/config.toml"
ax() { "$bin/astynomux-cli" --config "$d/config.toml" "$@"; }
"$bin/astynomux" --config "$d/config.toml" &
```

Once **No sessions** appears, run:

```bash
"$bin/astynomux-cli" --config "$d/config.toml" watch > "$d/watch.ndjson" &
watcher=$!
mkfifo "$d/steps"
ledger=$(ax create ledger -- sh -c 'printf "Working..."; exec cat')
review=$(ax create release-review -- sh -c '
  draw() { printf "\033[2J\033[H%s" "$1"; }
  draw "Working..."
  IFS= read -r step < "$1" || exit
  draw "Continue? [y/N]"
  IFS= read -r answer || exit
  draw "Thinking..."
  IFS= read -r step < "$1" || exit
  draw "Task complete"
' sh "$d/steps")
ax split "$review" horizontal -- cat
ax create notes
```

1. Click `ledger`. Both agents should be working; `notes` is idle. Leave `release-review` unopened.
2. Run `printf 'ask\n' > "$d/steps"`. Click `release-review` when it moves to **Needs you**. Type `y` and Enter without clicking either pane. The row returns to **Sessions** as working.
3. Run `printf 'finish\n' > "$d/steps"`, then `cat "$d/watch.ndjson"`. Compare the four review events and their pane ID with the sidebar and pane toolbar. `ax inspect "$review"` shows the other pane as daemon focus. `kill "$watcher"` stops only the watcher; closing the window does not kill the sessions.

## Contract for the next phase

- The daemon protocol is **1.3**. The **1.2** `subscribe` operation has an atomic cut of *classified panes*, followed by `agent_event` and `agent_cleared`, not session records. The client applies every change in order; GPUI paints the latest complete cut, not an event history. A reconnect replaces stale state.
- `DaemonClient::watch` supplies `SessionSnapshot.sessions`, `.agents` keyed by `(session, pane)`, and `.pane_labels` from launch metadata. Neither `inspect`'s last event nor a terminal frame supplies sidebar state. New classified sessions trigger a name lookup; silent creates/removals still need the pre-existing one-second roster discovery. Labels may briefly be unknown while `inspect` is in flight.
- One session, one row, one exact pane target. Priority: waiting for input, working, error, blocked, done, no classification. Ties within a session prefer daemon focus, then lowest pane ID. **Idle** is presentation for absence, never a sixth wire state. For a screen observer, the caption is the launch executable or `Shell`, not a guessed runtime inside it.

## Tests

`cargo build` and `cargo test` from the workspace root include Phase 1. On macOS arm64 and Ubuntu arm64 the full suite passed **169 tests**, with **8 helper workloads ignored**. One Ubuntu run hit the existing PTY test's nonblocking `WouldBlock` at `crates/core/tests/sessions.rs:214`; the exact test and the full default suite passed on rerun, without daemon changes. Use `(umask 077; cargo test)` on a host whose login umask creates group-writable test directories.

```bash
cargo test -p astynomux
cargo test -p astynomux-client feed::tests
cargo test -p astynomux-cli --test desktop_client --test agent_events
```

These cover ordering and clear/replacement, target selection across stale inspections, pane visibility on narrow windows, launch labels before the first event, discovery with the periodic timer out of reach, and complete event equality between a CLI watcher and the desktop feed.
