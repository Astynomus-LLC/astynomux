# Desktop scaffold: cold start, live updates, reattach

This is the archived Phase 2 Prompt 1 session-list demo. For the current UI and run instructions see the [pane grid demo](pane-grid-demo.md). These captures are native windows, not mockups. The two sessions below were created by the CLI, not by the desktop.

- **Cold start (macOS arm64):** There was no socket or daemon for a fresh config. Opening the window started `astynomux-core` (PID `64232`) and showed only [No sessions](desktop-empty.png).
- **Live list:** `astynomux-cli list` printed the rows below. Pane 4 changed from [working](desktop-working.png) to [waiting for input](desktop-waiting.png); its process stayed `running`. Changing the native window’s appearance switched the [same list to light mode](desktop-light.png) without a daemon event.
- **Quit and reopen:** Closing the last window left PID `64232` holding `data/state.lock`. The CLI still returned byte-for-byte the same list. A new desktop process showed the waiting state without another event, attached to the same PID. A separate cold-restore run also verified that explicitly stopping the daemon and reopening the desktop restores both sessions as `stopped`.
- **Linux arm64:** The original scaffold was exercised on Ubuntu 24.04/X11 (Xvfb). Ctrl-Q exited the desktop, not daemon PID `22005`; [the original X11 capture](desktop-linux.png) records the waiting state after reattach. It predates the current chrome; the macOS captures above are the visual reference.

```text
1	archive	stopped
3	review	running
```

The macOS screenshots used ScreenCaptureKit restricted to the app's own window, linked into a verification build of the same Rust entry point. The shipping binary was also observed independently through WindowServer: desktop PIDs `58824` and `58857` opened separate windows before and after a normal quit, and daemon PID `58846` served the same running session across both. Windows x86-64 GUI, CLI and daemon executables were cross-built; their runtime was not tested. Wayland was not exercised.

## Repeat locally (macOS or Linux, Bash)

From the workspace root:

```bash
cargo build
bin="$PWD/target/debug"
demo=$(mktemp -d /tmp/ax-desktop.XXXXXXXX)
printf "data_dir = 'data'\nsocket_path = 'ipc/s'\n" > "$demo/config.toml"
ax() { "$bin/astynomux-cli" --config "$demo/config.toml" "$@"; }
open_desktop() { "$bin/astynomux" --config "$demo/config.toml" & }
open_desktop
```

When the window says **No sessions**, run:

```bash
writer=$(lsof -t "$demo/data/state.lock")
ax create archive -- "$bin/astynomux-cli" --help
review=$(ax create review --adapter pi -- "$bin/astynomux-cli" ingest)
ax send "$review" $'{"type":"agent_start"}\r'
```

After **working** appears, send a second native harness record and save the CLI list:

```bash
ax send "$review" $'{"type":"tool_execution_start","toolName":"ask"}\r'
ax list | tee "$demo/before"
```

Compare the rows in the window. Quit normally, then run:

```bash
ax list > "$demo/after" && cmp "$demo/before" "$demo/after"
open_desktop
```

The waiting label should be present without another `send`. `lsof -t "$demo/data/state.lock"` should still print `$writer`. After closing the final window, stop **only this private demo daemon** if desired:

```bash
[[ $(lsof -t "$demo/data/state.lock") == "$writer" ]] && kill -TERM "$writer"
```

## Regression tests

`cargo test` runs the full workspace. `cargo test -p astynomux-client` covers the launch race, readiness failure paths and protocol feed. `cargo test -p astynomux-cli --test desktop_client` compares the client projection against the real CLI while the real daemon and PTY deliver agent transitions.

The full workspace passed on macOS and Ubuntu arm64 (146 passed, eight helper workloads ignored). On the Ubuntu VM, use `(umask 077; cargo test)`: its login umask was `0002`, which makes some older Phase 1 test directories group-writable and correctly rejected by the daemon. The new client and real-CLI integration tests also passed under `0002`.
