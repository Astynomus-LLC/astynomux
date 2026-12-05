# Pane grid demo

![Two native terminal panes with independent agent replies](pane-grid.png)

## What ran

On macOS arm64, **New tab** opened a shell and **Split right** opened a second one. Each ran a separate interactive `omp` process. Both used a sandboxed, loopback-only llama.cpp server; “Haiku 4.5” in the agent chrome was the configured model alias, not a hosted service. Input came from AppKit events on the actual desktop window. ScreenCaptureKit captured only that window. Independent read-only daemon connections supplied the dimensions and grid comparisons.

- **Focus and live output:** Clicking the left pane and asking for 19 + 23 produced `Amber total 42.` Clicking the right and asking for 7 × 9 produced `Blue total 63.` Both replies appeared in the window; neither prompt appeared in the other pane's grid.
- **Reflow:** A window resize took the session canvas from 136 × 31 to 120 × 25 cells. Both attached leaf frames went from 68 × 31 to 60 × 25. **Size… → Cols −** on the right then produced a 59-column leaf and a 118-column canvas. **Fit window** restored 120 columns.
- **Tabs and panes:** A second tab showed a new shell, not either conversation. Switching back showed both replies at exactly the same sizes. **Split down** in the spare tab added pane 11 below pane 10. Confirming **Close pane** removed only 11. Closing the tab with **×** left session 9 running, and **Sessions** could attach an existing session without creating another.
- **Close and reopen:** Closing the last native window exited desktop PID `67984`. Both sessions still appeared as running on the socket. Desktop PID `68020` reopened session 6 without any terminal input. Daemon PID `67589` and agent PIDs `67730` and `67763` had unchanged process start times. Asked for its previous answer, the [reattached right agent answered `Blue total 63.` again](pane-grid-reopened.png); the left received no such question.
- **Keys and history:** A raw-mode child received `1b 5b 41 1b 01 03 78` for Up, Esc, Ctrl-A, Ctrl-C, `x`. In a separate run, Shift+Page Up held rows `072`–`096` on screen while the child wrote 18 more numbered lines and an end marker. Shift+Page Down returned to the marker.
- **Cell placement:** The [native cell sample](pane-cells.png) shows indexed and RGB colors, bold/dim/italic/inverse/strike and five underline shapes. The final delimiters line up for `e` + combining acute versus `1`, and for `界` versus `23`. Default: 14 px Menlo on macOS, DejaVu Sans Mono on Linux, Consolas on Windows.

Ubuntu arm64/X11 (Xvfb) also opened the shipping binary. Separate shell markers stayed in their own panes, a window resize changed the canvas from 119 × 29 to 97 × 24, and a [new desktop process showed both markers](pane-grid-linux.png). Windows x86-64 desktop, CLI and daemon **cross-built** for `x86_64-pc-windows-gnullvm`; no Windows window or Wayland session was exercised.

## Repeat

1. From the workspace root, run `cargo build` and `cargo run -p astynomux`. For an isolated run, use `cargo run -p astynomux -- --config /absolute/path/to/config.toml` with `data_dir = 'data'` and `socket_path = 'ipc/s'` in a private directory. Use that same config for the CLI.
2. Select **New tab**, launch your agent, select **Split right**, and launch a second copy. Click each pane before typing a distinct question. Resize the window. `astynomux-cli inspect SESSION` shows the shared tree and canvas; the addressed `attach` frames give each leaf's size.
3. Open a new tab, switch to the original and back, then close the extra tab with **×**. Check `astynomux-cli list`; the extra session still exists. Close the desktop window and relaunch with the same config. The original session reattaches, or select it from **Sessions**. Send a follow-up to one of the agents. This checks continuity, not just persistence of a screenshot.

`cargo test` runs the whole workspace, including Phase 1. On macOS and Ubuntu arm64: **162 passed, 0 failed, 8 ignored** (helper workloads). On Unix use `(umask 077; cargo test)` if the login umask makes temporary directories group-writable. For the new coverage alone:

```sh
cargo test -p astynomux-client
cargo test -p astynomux
cargo test -p astynomux-cli --test desktop_client
```

## Contract for the next desktop phase

The repository's [protocol](../PROTOCOL.md) is **1.3**, not 1.2. Terminal `frame`/`ended`/`detached` records are still 1.0. `DaemonClient::watch_pane` applies every ordered history splice to its retained rows before publishing a complete grid, even when the shell skips intermediate paints. A reconnect starts with a new full cut, not the previous stream's revision. Scrollback anchors are absolute physical row IDs; if an anchored row is no longer retained the view clamps, and a new stream starts at the live bottom.

`inspect` supplies the tree and canvas, not a stream of screen rectangles; `Layout::rectangles` is the shared partitioner. The shell inspects after layout controls and polls the visible session for external changes. `resize` targets a leaf, but the daemon preserves split proportions by resizing the shared canvas. There is no arbitrary draggable divider. New tabs create default-shell sessions. Tabs, selected pane and scroll position are view state; closing a tab or the app never sends `kill` or `close_pane`. Reopening selects an existing session, not a saved desktop tab strip.
