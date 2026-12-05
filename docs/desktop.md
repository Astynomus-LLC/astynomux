# Desktop guide

## Build and open

Use stable Rust and install the prerequisites for your platform:

- **macOS:** Xcode or the Xcode Command Line Tools. Browser preview uses system WebKit.
- **Linux:** Install the [GPUI build libraries for your distribution](https://github.com/zed-industries/zed/blob/69e2130295c2649963eb639fc70b4f2ee8ea1624/script/linux), plus GTK 3 and WebKitGTK 4.1 development packages (`libwebkit2gtk-4.1-dev` on Ubuntu). Use a Vulkan-capable X11 or Wayland display. On native Wayland, preview opens in a separate app-managed window.
- **Windows:** Install the MSVC C++ tools, Windows SDK (`fxc.exe` for release shaders), and the stable WebView2 Runtime for preview. GNU/LLVM builds also need the matching `WebView2Loader.dll` next to the executable.

From the repository root, run `cargo build`, then `target/debug/astynomux` (`.exe` on Windows). The desktop connects to the daemon or starts it if needed. For the CLI commands below, put `target/debug` on `PATH`. If you launch the desktop with `--config PATH`, pass the same option **before** the CLI command.

## Sessions, panes and shortcuts

Click **+** for a new shell session. **Spaces** groups sessions by directory; **Agents** lists sessions even when their tabs are closed. Select **Needs you** to jump to the pane waiting for input. Use a row’s **⋯** menu to pin a session or move it to **Settled**. Settling keeps the session; the five-second **Undo** restores its sidebar state, not a stopped process.

Click a pane to direct input there. **Pane…** splits or resizes the focused pane. **Cols / Rows** sets its size in terminal cells and can resize siblings; **Fit window** fits the session to the window again. Scroll up for retained output and back to the bottom to follow new output.

**Close pane…** asks before terminating the pane. The **× on a tab** only detaches it: reopen the session from the sidebar. Quitting the desktop also leaves the daemon and its children running.

| Action | macOS | Linux / Windows |
| --- | --- | --- |
| New / detach tab | Cmd-T / Cmd-W | Ctrl-Shift-T / Ctrl-Shift-W |
| Next / previous tab | Ctrl-Tab / Ctrl-Shift-Tab | Ctrl-Tab / Ctrl-Shift-Tab |
| Focus sidebar (↑/↓, Enter to open, Esc to return) | Cmd-Shift-O | Ctrl-Shift-O |
| Split right / down | Cmd-D / Cmd-Shift-D | Ctrl-Shift-D / Ctrl-Shift-E |
| Close pane | Cmd-Shift-W | Ctrl-Alt-W |
| Toggle changes / panes | Cmd-Shift-J | Ctrl-Shift-J |
| Toggle browser preview | Cmd-Shift-B | Ctrl-Shift-B |
| Settings | Cmd-, | Ctrl-, |
| Quit desktop | Cmd-Q | Ctrl-Shift-Q |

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

Open **Settings** at the bottom of the sidebar; **Esc** returns to the workspace.

- **General:** Toggle native agent UI or choose Phone, Tablet or Desktop preview widths (390, 768 or 1280 CSS pixels). These change layout width, not the browser engine or device type.
- **Appearance:** Choose a light, dark or system frame, adjust colors or use local artwork.
- **Plugins:** Install a local package, enable it and grant permissions separately. This is also where you select a window layout and enable mods.
- **Settling:** Set inactivity, closed-PR and worktree cleanup rules, or exclude individual sessions. Saved rules apply without restarting the daemon.
