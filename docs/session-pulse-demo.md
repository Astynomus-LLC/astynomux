# Session Pulse

[Sample source](../crates/plugins/examples/session-pulse.js) · [Plugin API v1](plugin-api-v1.md#session-pulse)

## Observed in the shipping window

On Linux arm64/X11, **Install** reported `Installed session-pulse · disabled`; the installed file compared byte-for-byte equal to the example. **Enable** showed `Declared permissions: none`. The normal session sidebar displayed **Session pulse** below the attention list. Both the terminal pane footer and the app footer displayed **Waiting: 3**.

| User input | Visible destination |
|---|---|
| From cedar: Ctrl-Shift-P, type `waiting`, Return | larch · Session 3, Pane 4 |
| Ctrl-Alt-J | maple · Session 5, Pane 6 |
| Menus… → session-pulse · Jump to next waiting agent | cedar · Session 1, Pane 2 (wrapped) |

![Native window: filtered palette, three jumps, then a live state change](screenshots/session-pulse.gif)

With cedar still selected, the daemon reported `waiting_for_input → working`, `source: pi`, `confidence: high`. Without a click, the sidebar showed **working**, its activity time changed to **17:03:18 UTC**, and both waiting counts fell to **2**. An atomic save changing only the installed panel title to **Session pulse (saved)** appeared in that window with the same selected pane, state and count. No restart or new agent event was required.

Enabling `rival` was refused: `Shortcut ctrl-alt-j for rival.claim already belongs to session-pulse.next-waiting`. Its status provider did not appear. Ctrl-Alt-J still jumped from cedar to larch. In **Shortcuts: claim**, choosing **K** and then **Reload** enabled `rival`. Ctrl-Alt-K changed **Rival key presses** to **1** without switching tabs; Ctrl-Alt-J switched to maple without incrementing the rival counter. All three sessions remained running.

![Desktop refusing the rival binding and naming its owner](screenshots/session-pulse-conflict.png)

## Repeat with local processes

Build the workspace. Use a fresh, private config directory and put `data_dir = 'data'` and `socket_path = 'ipc/s'` on separate lines in its `config.toml`. Open `target/debug/astynomux --config /absolute/path/to/config.toml`. The desktop writes `examples/session-pulse.js` beside that file. Use **Settings → Plugins → Install** with the example's absolute path; choose **Enable** and return to the workspace. No manifest, grant or network service is required.

Create three waiting agents against that same daemon. For example, in Bash on macOS or Linux:

```bash
bin="$PWD/target/debug"
ax() { "$bin/astynomux-cli" --config "$config" "$@"; }  # set config to the absolute TOML path
for name in cedar larch maple; do
  id=$(ax create "$name" --adapter pi -- "$bin/astynomux-cli" ingest)
  ax send "$id" $'{"type":"tool_execution_start","toolName":"ask"}\r'
done
```

Here the CLI is the local test producer. Only the daemon sees its input; the plugin reads the same normalized subscription a real agent would produce. Select **cedar**. Open **Commands**, filter to `waiting`, and press Return. Press **Ctrl-Alt-J**, then open **Menus…** and choose **Jump to next waiting agent**. For a live state change without clicking the window, use `ax send "$session" $'{"type":"agent_start"}\r'` with the selected session ID from `ax list`.

To demonstrate a collision, save the following as `rival.js` outside `plugins/`. Install and enable it **after** Session Pulse:

```js
let presses = 0;
api.status.register('presses', 'Rival key presses', '0');
api.commands.register('claim', 'Count rival key press', () => api.status.set('presses', String(++presses)));
api.keys.bind('ctrl-alt-j', 'claim');
```

To change the running sample, save the **installed** `plugins/session-pulse.js`, not the install source. Disabling the plugin removes its command, key, panel and status indicators; it does not close a daemon session.

## Regression commands

```sh
cargo build
cargo test
cargo test -p astynomux-cli --test plugin_events session_pulse
cargo test -p astynomux-plugins pulse_wraps
cargo test -p astynomux-plugins shortcut
cargo test -p astynomux palette_filters
cargo test -p astynomux live_panel_shares
```

The macOS arm64 workspace build and tests passed, including Phase 1 (457 libtest cases passed, 10 ignored, plus the standalone daemon-socket checks). WindowServer reported a 972 × 615 on-screen window. The demonstration above used the Linux arm64 build with real X11 input on an isolated display, not a macOS capture or model inference. Windows x86-64 GUI and daemon executables cross-linked; a native Windows window and Wayland were not exercised.

## Contract for the next phase

The daemon and wire protocol are unchanged. The shell remains pinned to GPUI 0.2.2. Prior phases shipped QuickJS guests and generation-bound command registrations, a footer menu, layout-selected panel docks and app-footer status, but no searchable command palette or command-scoped navigation. This phase projects those same registrations into the new surfaces. The only new guest calls are `api.workspace.subscribeSelection` and `api.workspace.focusSession`; shortcut overrides are trusted desktop preferences, not guest authority. The generated `AGENTS.md` beside the desktop config describes the running API.
