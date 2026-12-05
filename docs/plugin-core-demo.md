# Desktop plugin core: install, call, unload, refuse

[API v1, manifest, author example and team-sync design](plugin-api-v1.md) · [Native pane, sidebar and footer capture](plugin-core-live.png) · [Undeclared network refusal](plugin-core-denied.png)

## Repeat

1. `cargo build`. Create a temporary folder outside the config directory containing the `manifest.json` and `main.js` from the [author example](plugin-api-v1.md#what-an-author-writes). No plugin ships enabled. For a private demo, start `target/debug/astynomux --config /absolute/path/to/demo/config.toml` (use `.exe` on Windows). The demo config can contain `data_dir = 'data'` and `socket_path = 'ipc/s'` on separate lines.
2. Open **Plugins** in the tab strip (Cmd-Shift-P on macOS, Ctrl-Shift-P otherwise). Enter the package folder's path, **Install**, then **Enable**. Choose **Theme: Violet frame** and **Layout: My workspace**. Press Ctrl-Alt-K and click the native **Count** button. Alternatively, choose **Command: Count** in the manager and submit an empty argument. The command, shortcut and button use the same registered function.
3. **Plugins → Disable**. Return to the workspace and press the shortcut. Reopen the manager, **Enable → Reload**, close it, and use the shortcut again. To change code, edit the **installed copy**, not the original folder. A changed package does not inherit the old code's privileged grants.
4. To repeat the refusal, make another package with `id: "denied"`, `name: "Permission probe"` and `permissions: []`. Its entry is:

   ```js
   api.commands.register("process", "Request exec", () => api.exec.run(["git", "--version"]));
   api.commands.register("net", "Request network", () =>
     api.network.request({method: "GET", url: "http://127.0.0.1:9/"}));
   ```

   Install normally. Select **Manage → Enable**, choose each command, then Return. No permission confirmation is offered for an undeclared capability. Change the installed manifest to `permissions: ["exec"]` and **Reload**: the call is still denied until **Grant exec → Grant**. **Revoke exec** takes effect in the running desktop.

## Observed in the native app

On Ubuntu 26.10 arm64/X11, the normal Install control copied `manifest.json` and `main.js` into `plugins/desk/` and displayed **Installed desk · disabled**. Enable published seven named contributions plus the event subscription. In the selected layout, Ctrl-Alt-K set the sidebar and status to **1**; clicking the native pane button set both to **2**. A real daemon PTY running the CLI's `pi` ingress classified a question. `inspect` reported `state: waiting_for_input, source: pi`; the open plugin pane rendered `waiting_for_input` without reading PTY output or a harness hook. The [capture](plugin-core-live.png) is the actual window.

Disable removed the contributions. The old shortcut left the stored count at **2**. After enable and explicit reload the manager displayed **Reloaded desk** and the next shortcut produced **3**, also present in `plugin-host/storage/desk.json`.

The second plugin installed and enabled normally. Invoking its commands in the manager displayed:

```text
Error: denied.process: plugin error: exec permission must be declared and granted
Error: denied.net: plugin error: network permission must be declared and granted
```

After adding the `exec` declaration and reloading, execution was **still refused**. Cancelling the trusted confirmation left the grant set empty. Confirming it allowed the actual `git --version` command: code `0`, stdout `git version 2.55.0\n`, empty stderr. Revoking immediately restored the refusal. No network grant was given in that window.

## Automated checks and limits

```sh
cargo fmt --all -- --check
cargo build
cargo test
cargo test -p astynomux-plugins documented_consumer -- --nocapture
cargo test -p astynomux-plugins undeclared_and_ungranted -- --nocapture
cargo test -p astynomux-cli --test plugin_events
```

- macOS arm64: build and full workspace tests passed, including Phase 1, 32 plugin host tests, and the real daemon-to-plugin stream. **387 libtest cases passed**, ten helper entry points ignored, plus the standalone ACP socket cases. WindowServer reported a **960 × 608** native window. The locked display refused a window image; the interaction captures above are Linux, not macOS.
- Linux arm64: GUI and daemon linked, the window opened, and the 32 plugin tests plus `plugin_events` passed. The minimal X11 VM initially lacked a GPUI fallback font; installing `fonts-dejavu-core` allowed the normal binary to display. No Wayland runtime test.
- Windows x86-64: the GNU/LLVM cross-build linked both the GUI and daemon PE executables. **No native Windows window or subprocess/HTTP runtime test**. This target uses libclang for QuickJS bindings; the MSVC target has bundled bindings. The pinned GPUI and its existing platform requirements were not changed.
- The team-sync proof used a private loopback HTTP peer: it received an explicit bearer header and cursor, returned membership, and received the saved cursor again after reload. No public endpoint, enterprise login, distributed conflict test or production team service was exercised. Tests check that an ungranted HTTP request makes no connection to the loopback listener. Unrestricted native execution with both grants runs as the OS user; this is not a native-code sandbox.
