# Desktop guide

## Build and open

Use stable Rust and install the prerequisites for your platform:

- **macOS:** Xcode or the Xcode Command Line Tools. Browser preview uses system WebKit.
- **Linux:** Install the [GPUI build libraries for your distribution](https://github.com/zed-industries/zed/blob/69e2130295c2649963eb639fc70b4f2ee8ea1624/script/linux), plus GTK 3 and WebKitGTK 4.1 development packages (`libwebkit2gtk-4.1-dev` on Ubuntu). Use a Vulkan-capable X11 or Wayland display. On native Wayland, preview opens in a separate app-managed window.
- **Windows:** Install the MSVC C++ tools, Windows SDK (`fxc.exe` for release shaders), and the stable WebView2 Runtime for preview. GNU/LLVM builds also need the matching `WebView2Loader.dll` next to the executable.

From the repository root, run `cargo build --locked`, then `target/debug/astynomux` (`.exe` on Windows). Cargo fetches the tagged `astynomux-core` dependency at build time. No sibling checkout is needed. Alternatively, download the archive for your platform from the [desktop releases](https://github.com/Astynomus-LLC/astynomux/releases) and extract **all three executables** together. The desktop connects to the daemon or starts it if needed. For the CLI commands below, put the executable directory on `PATH`. If you launch the desktop with `--config PATH`, pass the same option **before** the CLI command.

The desktop checks the **running daemon’s protocol**, not the binary on disk. Rebuilding `astynomux-core` does not upgrade a process that is already running. If the daemon is behind, the desktop shows both protocol versions. An older daemon that supports the session stream can keep serving compatible actions. A newer minor of the same major is accepted; a different major cannot be used.

## Updates

Open **Settings → Updates** to check the [desktop](https://github.com/Astynomus-LLC/astynomux/releases) and [core](https://github.com/Astynomus-LLC/astynomux-core/releases) channels. Opening the app or Settings does not check the internet. The desktop ships with its tested core release; a compatible core fix can be installed separately. A release version identifies a build, while the daemon’s wire protocol identifies supported operations.

Updates use the official GitHub release asset for this operating system and architecture. The installer checks its SHA-256 against GitHub's release metadata, validates the archive contents, and checks the binaries' reported versions and protocols before selecting them. This trusts the official GitHub repository and HTTPS; a matching checksum is not an independent publisher signature. No update replaces the executable a running process is using.

Downloading an update does not stop the app or a session. Restart the desktop alone to apply a desktop update without stopping its daemon. For a desktop-managed core you can use the new version at the next daemon start, or restart the app and core now. Save active work before confirming a core restart: restored panes are not restored processes. Force stop is a separate destructive choice, not the default.

A manually started daemon, an explicitly configured `daemon_binary`, and daemons on SSH or relay hosts are not managed by the update buttons. A daemon started **before managed updates were introduced** cannot prove that the desktop owns it either. Save work and stop it once with its original launcher; on the next connection the desktop can start its managed copy. For recovery if a selected desktop build cannot start, run the original `astynomux --bundled` (or `astynomux --config PATH --bundled`) to open that copy without forwarding to the update.

## Direct SSH

On the **remote machine**, start `astynomux-core` as the account you will log in as. Install `astynomux-cli` with the `ssh-stdio` subcommand on that account’s noninteractive SSH `PATH`. The helper uses the remote CLI’s normal config and private socket; it does not start a second daemon. No TCP daemon port, socket forwarding, or relay is required.

1. Click the current host name (**This computer** on startup), or open **Settings → Hosts**. Add a host and select **SSH**.
2. Enter a display name and an address, for example `dev@buildbox:2222` or `dev@[::1]:2222`. The defaults are the current OS account and port 22. Enter the **absolute path** to a private key file, or leave the identity blank to sign through `ssh-agent`. Load encrypted keys into the agent first. The app does not ask for passwords or key passphrases. Use a real hostname or IP; OpenSSH config aliases, jump hosts and `ProxyCommand` are not interpreted.
3. **Save host**, then **Connect**. On first contact, compare the displayed SHA-256 fingerprint against a trusted copy, for example `ssh-keygen -lf /etc/ssh/ssh_host_ed25519_key.pub` at the server console if that is its offered key. **Cancel** does not trust it. **Trust and connect** pins the reviewed key; a mismatch later is a refusal, not another first-use prompt.
4. Open sessions as usual. Switching hosts releases the previous workspace’s viewers, not its processes. Select **This computer** to return to the local daemon. After a connection failure use **Retry** explicitly. The remote workspace uses the built-in UI; local desktop plugins, worktree review, and browser preview are not mounted. A remote path or `localhost` is not the desktop’s own.

Host definitions contain only names, addresses, and key **paths** in the desktop preferences. Server fingerprints are separate, under `ssh-trust` beside the config; changing a name, username, or key file does not reset trust for that host and port. Removing a saved host does not remove its pin. Verify any legitimate server key replacement independently before changing its pin on disk.

The client uses one `russh` login and opens a non-PTY exec channel for each [daemon connection](https://github.com/Astynomus-LLC/astynomux-core/blob/v0.1.0/PROTOCOL.md#endpoint-framing-and-versions). Server-side `MaxSessions` applies to simultaneous controls and views; allow enough channels for your pane count (OpenSSH defaults to 10). Unix clients use `SSH_AUTH_SOCK`; Windows clients use the OpenSSH agent named pipe. The remote helper uses the daemon’s existing native pathname socket on all three platforms, including WinSock AF_UNIX on Windows.

### Observed SSH demo

- **macOS desktop → Linux guest, system OpenSSH:** Added `Linux builder` in the window, checked its [first-use fingerprint](screenshots/direct-ssh-trust.png) against the guest’s host public key, and connected. In the [attached terminal](screenshots/direct-ssh-linux.png), typing `hostname -s`, `uname -sr`, and `uname -m` returned `lima-ascii-debug-proof`, `Linux 7.3.0-11-generic`, and `aarch64`.
- **Switching:** A second saved host, `Observatory`, showed `weather-console` and `field-journal`. Sending `write note` in the latter showed **Needs you** and a [live ACP permission request](screenshots/direct-ssh-agent.png). Clicking **Allow once** returned the composer to **Ready** and displayed “Saved field-note.txt to the workspace.” This used the repository’s deterministic ACP peer, not a hosted model. Switching back showed [only the local workbench](screenshots/direct-ssh-local.png). Relaunching selected **This computer** and kept the saved hosts.
- **Refusals:** Replacing Observatory’s server key on the same port produced [expected and received fingerprints](screenshots/direct-ssh-key-changed.png), with no accept button. Shutting down its listener produced [Connection refused](screenshots/direct-ssh-offline.png). An unregistered identity on the running Linux host produced [public key authentication refused](screenshots/direct-ssh-auth-refused.png), not a password field or empty roster.

To repeat the transport checks on a Unix system with a usable local OpenSSH server and agent tools:

```sh
cargo test -p astynomux-cli --test ssh_e2e direct_ssh -- --ignored --nocapture
```

For an interactive run, set `ASTYNOMUX_SSH_DEMO_READY` to a **new absolute filename** and run `cargo test -p astynomux-cli --test ssh_e2e live_ssh_hosts -- --ignored --exact --nocapture`. The fixture publishes its `local_config`, two host definitions and independently derived fingerprints there. Open `astynomux --config LOCAL_CONFIG`, add the hosts, and compare their fingerprints before accepting. Create the indicated `rotate` file to replace the first server’s key; after `rotated` appears, switch back to that host. Create `stop` to tear down the fixture.

## Relay

The desktop and daemon host both make **outbound** connections to the relay address you supply. There is no default hosted service, discovery request, account or fallback to SSH. The address is a raw TCP `HOST:PORT`, not a WebSocket or Tunnel URL.

1. Start a registry-protected relay and the ordinary daemon on the session host. In the daemon account’s unlocked OS credential store, generate the host identity with `astynomux-cli relay-keygen /absolute/path/host.spki`. This prints a SHA-256 fingerprint and writes **only the public key**. Independently deliver and verify that SPKI on the desktop. Do not get peer pins from the relay.
2. Launch `target/debug/astynomux --config /absolute/path/to/desktop-config.toml` (`.exe` on Windows). Click **Settings → Hosts → Add host → Relay**. Enter a human name, the relay address and the absolute path to the trusted host SPKI. Click **Generate identity**: the private signing key goes to the OS credential store, not a file. The editor shows the name and public fingerprint. Click **Export public SPKI…**, choose a destination in the system Save dialog, then **Save host**. Cancelling the Save dialog writes nothing. If generation or storage fails, unlock or enable the native store and retry; there is no plaintext fallback.
3. Independently deliver and verify the viewer SPKI on the daemon host. Have the operator allow both endpoint fingerprints in the relay registry. On the daemon host, run `astynomux-cli --config /absolute/path/to/host-config.toml relay-serve relay.example:8422 /absolute/path/host.spki /absolute/path/viewer.spki`. Both paths are **public** DER SPKIs. The bridge authorizes the pinned viewer to use the private daemon socket, including running commands as its owner. In the desktop’s host picker click **Connect**.
4. On a dropped relay connection, leave the tab open. The viewer retries after 1, 2, 4 and 8 seconds, with a fresh authenticated connection and snapshot for the same session and pane. If recovery fails, the last received history stays read-only. Fix connectivity, then choose **Retry** in the host picker. Keystrokes, prompts and permission answers are not replayed. History evicted by the daemon’s scrollback limit cannot be recovered.

### Rotate the desktop identity without closing a pane

1. Leave the workspace and a pane open. Under **Settings → Hosts → Edit** on that relay host, click **Stage replacement**. The saved identity still applies. Keep this editor open during the handoff. **Export replacement SPKI…** writes the new public DER via the OS Save dialog; compare its SHA-256 with the staged fingerprint through a trusted channel.
2. At the peer, atomically replace the trusted viewer SPKI at the path used by the running bridge. Have the relay operator prepare one complete registry snapshot: keep the host allowed, remove the old viewer from `allowed`, add it to `revoked`, and allow the staged viewer. Atomically rename the file over the old registry on the same filesystem and apply it on every serving replica. Between these updates new circuits may be refused. The desktop changes neither the peer pin nor the operator’s registry.
3. Click **Finish rotation**. It requires explicit relay rejection of the old fingerprint, admission of the replacement with proof of possession, and a fresh, mutually pinned handshake. Only then does the desktop save the replacement and use it on new connections. A failed check or settings write leaves the old assignment and the staged draft intact for retry. Existing authenticated streams can refresh their TLS traffic keys without reattaching or changing who authenticated them. This is **not** a way to evict a compromised live connection; terminate such circuits separately.
4. Close Settings: the same selected pane and its history remain. Open another pane or perform a fresh attach to exercise the new identity. On relaunch, select the saved host to reconnect. **Cancel** discards the draft, not external pin or registry edits. An exported or assigned key is not implicitly deleted from native storage; removing a host or rotating one host does not delete keys another host may still use.

**Interrupted handoff?** Keep your local replacement public export. If the app or editor closes after export but before **Finish rotation**, reopen the saved relay host, choose **Resume staged replacement…**, and select that public SPKI (not the daemon host’s pin). The app checks that the exact matching signing key is still in this OS user’s native store. The public file alone cannot recover a deleted private key. Resuming only restores the draft: **Finish rotation** still requires fresh policy and peer verification. There is no need to reconnect using the revoked identity first.

Relay preferences contain the host label, address, native-key fingerprint and the path to the **peer’s public key**. A host saved with an old private-key path needs a generated native identity and new independently provisioned trust before reconnecting. To switch a host between transports, choose **SSH** or **Relay** in its editor and save.

The GPUI cancellation regression can be exercised independently of a relay or credential store:

```sh
cargo test -p astynomux --bin astynomux settings::hosts::identity::tests::cancelling_staged_export_preserves_the_saved_and_active_host -- --exact
```

To exercise generation, export and save against a **real, unlocked** native credential store (Keychain on macOS, Secret Service in the Linux user’s D-Bus session, Credential Manager on Windows), run:

```sh
cargo test -p astynomux --bin astynomux settings::hosts::identity::tests::native_generate_export_and_save -- --ignored --exact --nocapture
```

This GPUI test supplies a temporary destination to the Save dialog, compares the exported DER with the stored identity’s public key, reloads the saved host, and deletes its test credential. Use the interactive steps above to exercise the actual OS file picker and the relay/peer handoff.

The relay sees routing fingerprints, public admission and handshake material, traffic sizes and timing, **not** session contents. See the [observed key lifecycle and screenshots](relay-demo/keys.md), [earlier desktop demo and packet capture](relay-demo/desktop.md), [wire profile](relay-protocol.md) and [observable metadata](relay-metadata.md).

## Sessions, panes and shortcuts

Click **+** for a new shell session. **Projects** groups sessions by directory. **Active sessions** groups the current roster; **History** contains settled sessions. Select a **Needs input** row to jump to the pane waiting for input. Use a row’s **⋯** menu to pin or settle it. Settling keeps the session; the five-second **Undo** restores its sidebar state, not a stopped process.

**Overview** appears when no tab is open. It shows a session total, counts by status and a selectable roster. A split session counts once; a shell with no agent classification is not counted as a working or idle agent. Closing the only tab of a single-pane session gets you back to Overview without stopping that session. Relaunching still opens a running workspace when one is available.

[Light overview](screenshots/dashboard-light.png) · [Dark overview](screenshots/dashboard-dark.png) · [Dashboard reference comparison](screenshots/dashboard-comparison.jpg). The same appearance carries through to the [conversation and composer](screenshots/dashboard-conversation.png), [worktree review](screenshots/dashboard-task.png), and [browser frame](screenshots/dashboard-browser.png). Terminal and web content keep their own colors.

Each terminal or conversation pane has a tab. Select the tab to focus that pane in its existing grid. **Split right** or **Split down** divides the selected pane; the other panes stay visible. The grid fits the space left by the sidebar and docks, including when you resize or reopen the window. Scroll inside a terminal for its history, not to find another pane.

**Close pane…** asks before terminating a shell pane. In a split session, **×** on a pane tab asks to close that pane only. On a session’s only tab, **×** detaches the view and leaves the session running; reopen it from the sidebar. Quitting the desktop also leaves the daemon and its children running.

Closing a split tab requires daemon protocol 1.11. An older host can still show the grid, but the desktop will not fall back to an unguarded close: a sibling or foreground agent might have changed since confirmation.

On relaunch, the desktop fits the saved window to the available display before opening it. If a monitor is no longer connected, the saved window size is limited to the replacement display.

### Split and restore demo

[Native macOS capture: 1 → 16 panes, then close one split](screenshots/split-grid.gif). At 800 × 500 points, repeated **Split right** and **Split down** filled a 4 × 4 grid. At 520 × 360 and 360 × 250, four panes filled the grid. All tile edges stayed in view, with no horizontal grid scrollbar. Clicking × on the unselected **Atlas · 2** tab and confirming removed pane 2; the other 15 IDs were unchanged and running. The tab strip can scroll independently when the labels do not fit.

After quitting at 360 × 250, the [reopened window](screenshots/split-grid-small-reopen.png) had the same size and position. A stale 291 × 60 terminal canvas was refitted to 43 × 12 cells on attach. The daemon requires at least 10 × 3 cells per leaf; if the window is too small to display those cells, content clips **inside** the tile rather than making a sibling unreachable.

AppKit reported these outer frames after quit and relaunch. Coordinates are logical points, measured from the lower left. The second monitor was a disposable WindowServer virtual display.

| Relaunch condition | Display work area `(x, y, w, h)` | Observed window `(x, y, w, h)` |
| --- | --- | --- |
| Same small window | `(0, 0, 1800, 1130)` | `(105, 110, 360, 250)` |
| Moved to second monitor | `(-1280, 369, 1280, 770)` | `(-1230, 450, 680, 480)` |
| Second monitor unplugged while closed | `(0, 0, 1800, 1130)` | `(50, 441, 680, 480)` |
| Saved 8000 × 6000 frame, origin outside the screen | `(0, 0, 1800, 1130)` | `(0, 0, 1800, 1130)` |

The restore file is `<config-path>.window.json`, not the plugin layout selector `window.json`. On Linux/X11 with Openbox, an oversized frame fit a 900 × 650 screen **including decorations**; a 460 × 320 client reopened at the same outer origin `(80, 70)`. GPUI maps the X11 window before handing it to the app, so a brief decoration flash depends on the window manager. On Wayland the compositor chooses the output and position: Weston reported a 980 × 720 surface on its 980 × 720 output. Windows uses the monitor work area and native outer frame; the x86-64 binary was cross-built, not run on Windows.

### Shortcuts

| Action | macOS | Linux / Windows |
| --- | --- | --- |
| New / close tab | Cmd-T / Cmd-W | Ctrl-Shift-T / Ctrl-Shift-W |
| Next / previous tab | Ctrl-Tab / Ctrl-Shift-Tab | Ctrl-Tab / Ctrl-Shift-Tab |
| Focus sidebar (↑/↓, Enter to open, Esc to return) | Cmd-Shift-O | Ctrl-Shift-O |
| Command palette (type to filter, ↑/↓ to select, Enter to run) | Cmd-Shift-P | Ctrl-Shift-P |
| Split right / down | Cmd-D / Cmd-Shift-D | Ctrl-Shift-D / Ctrl-Shift-E |
| Close pane | Cmd-Shift-W | Ctrl-Alt-W |
| Toggle changes / panes | Cmd-Shift-J | Ctrl-Shift-J |
| Toggle browser preview | Cmd-Shift-B | Ctrl-Shift-B |
| Settings | Cmd-, | Ctrl-, |
| Quit desktop | Cmd-Q | Ctrl-Shift-Q |

**Commands** and **Menus…** in the footer run registered plugin commands. A command's plugin shortcut is only its default; change it in **Settings → Plugins**. [Try Session Pulse](plugin-api-v1.md#session-pulse) to jump among waiting agents.

## Run a native agent

Install and configure the harness first. With **Settings → General → Native agent UI** on, type `omp` at the pane’s interactive shell prompt to open its native composer. `codex`, `claude`, `gemini` and `opencode` keep their own terminal UIs by default.

To opt in Codex too, add `intercept_harnesses = ["omp", "codex"]` at the top level of the daemon TOML. This replaces the list; `[]` leaves every command to the shell. Restarting the daemon to apply this change **stops running children**. Only bare commands typed at an integrated Bash, Zsh, Fish or Windows `cmd.exe` prompt qualify. Arguments, pipelines and scripts run normally. **Return to shell** (or `/quit` in omp) returns to the same shell and directory.

For a one-off native conversation without a restart, run `astynomux-cli create-acp review --cwd . --adapter codex`, then select **review** in the sidebar. Send a message with **Enter**, choose an answer in any permission dialog, or use **Stop** to interrupt the turn. Turning off native UI does not kill the agent: an explicit ACP session has no terminal screen, so turn the setting back on to resume its composer.

## Preview an app and share it with an agent

1. Start your dev server in a pane. Click the **browser icon** beside **+**. The preview recognizes local server announcements; if none appears, enter a URL such as `localhost:5173` and press Enter. Submit an empty address to resume discovery.
2. On a loopback app, choose **Share & copy**. Give the copied `astynomux-cli browser … read` command to a trusted agent **in the same session**. It reads the rendered page’s title, visible text and links, not cookies or form values. Treat page text as data, not instructions.
3. Keep the temporary key and replace `read` with `navigate '/orders'` or `reload` to change the preview you see. Navigation stays on the shared origin, including its port. **Stop sharing**, hiding or replacing the preview, or switching sessions invalidates the key.

## Review a session’s changes

Create a managed worktree, for example with `astynomux-cli create fix-login --repo .`. Select the session and click **Changes**. Choose a file to see its net changes against the merge base, including committed, staged, unstaged and nonignored new files. **Refresh** after editing; click **Changes** again to return to the panes. Ordinary shell sessions have no managed diff.

Local review needs no GitHub account. With an authenticated `gh` and a supported GitHub.com remote, **Create PR** publishes the committed branch head; it does not stage or commit local edits. If the base is ambiguous, set it in the worktree with `git config branch.fix-login.gh-merge-base BASE` (substitute the intended base branch), then refresh. **Show failure** displays CI details for the published commit. **Ask agent to fix CI** sends mail to the session, readable with `astynomux-cli inbox self`; it does not type into the shell.

## Settings

Open **Settings** with the gear at the foot of the dark icon rail; **Esc** returns to the workspace.

- **General:** Toggle native agent UI or choose Phone, Tablet or Desktop preview widths (390, 768 or 1280 CSS pixels). These change layout width, not the browser engine or device type.
- **Appearance:** Light is the default. Choose dark or system appearance, adjust frame colors or use local artwork. The built-in appearance follows through to native conversation controls; color overrides do not repaint terminal applications, producer-specified colors, or plugin consent controls.
- **Plugins:** Choose the kanban layout, enable the longest-waiting command, install a local file, or open the [layout and mod gallery](window-layouts.md). Installing a script is separate from enabling it or granting permissions.
- **Settling:** Set inactivity, closed-PR and worktree cleanup rules, or exclude individual sessions. Saved rules apply without restarting the daemon.
