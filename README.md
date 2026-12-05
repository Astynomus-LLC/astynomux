# Astynomux

Astynomux is a local, single-user agent and terminal multiplexer. [`astynomux-core`](crates/core/README.md) is the headless daemon and library; it owns sessions, ACP conversations, PTYs and persistence. `astynomux` is the native GUI and `astynomux-cli` is the command-line client. Both use the [local socket protocol](PROTOCOL.md). Closing either client leaves the children running. Restarting the daemon restores the [last checkpoint](PERSISTENCE.md): same panes, layout, retained content and worktrees, **no running children**. The [Phase 0 spec](docs/phase0-spec.md) describes later phases.

## Open the desktop

Run `cargo build`, then `target/debug/astynomux` (`.exe` on Windows). Use `--config PATH` to select a different [config file](#configuration); pass the same path to the CLI. No separate daemon command is needed. Closing the window or choosing Quit closes the client, **not** `astynomux-core`.

The app first connects to the configured socket. Only an absent or refused endpoint triggers launch. Concurrent desktop launches coordinate before starting a child. The app waits up to ten seconds for readiness and reports startup errors in the window. A bad reply or access error is not permission to replace a listener.

Executable lookup, in order:

1. The optional `daemon_binary` path in the same TOML, resolved relative to that file. A bad explicit path is an error.
2. `astynomux-core` (`astynomux-core.exe` on Windows) alongside the desktop executable.
3. The same executable name on `PATH`.

Existing sockets, config paths, and saved sessions keep their names. If you pinned `daemon_binary` in your config, update that path when you install the renamed executable.

Each tab is a **view of one daemon session**. At startup the window opens the first running session, or the first saved session if none are running. **Spaces** groups sessions by worktree or launch directory; it is not a separate workspace store. The **Agents** rail keeps every session reachable, attached or not. **Needs you** contains only agents waiting for input; the rest are ordered working, error, blocked, done, then idle. Click a row to open or switch tabs and focus the pane whose status is shown. **+** creates a fresh default shell with no copied panes or history.

One session gets one row. In a split, the highest-priority observed pane supplies both the status and the click target. Ties favor the daemon-focused pane, then the lowest pane ID; equally ranked sessions keep their roster order. **Idle** counts adapter-configured sessions with no reported agent state; **Unclassified** keeps ordinary shells reachable without counting them as agents. The footer counts classified or adapter-configured *panes*. A shell does not reveal the name of a program later typed into it.

Use the **⋯** menu on a session row to pin, settle, un-settle, or disable auto-settle for that session. You can also drag a row to **Settled** or back to **Active**. Settling unpins the session without deleting it. Un-settling or sending a new message brings it to the top of Active. **Undo** is available for five seconds; it restores sidebar state, not a stopped process. A settled tab still shows its retained terminal output or conversation. To stop a dedicated terminal action on settle, use `astynomux-cli stop-on-settle ID on [PANE]`.

Click a pane to focus it. Its header shows the adapter or launch program and the launch directory. **Pane…** contains **Split right**, **Split down**, resizing, and **Close pane…**, which confirms before terminating the pane. The cursor and thin border mark the input target. The **× on a tab** only detaches: you can reopen it from the sidebar. Switching tabs does not resize or signal either session.

Resize the window to fit the visible session. **Cols / Rows** changes the selected pane in cells; **Fit window** returns to the available space. The daemon splits in halves, with the odd cell on the right/bottom: changing a leaf's size changes the session canvas and can resize siblings, not move a divider independently. An already attached or stopped session opens at its existing size. Scroll the wheel/trackpad for retained history. **Shift+Page Up/Down** also scrolls in plain keyboard mode; in Kitty mode these are application keys. Output does not reset your position; scroll back to the live bottom to follow again.

Terminal panes render direct [Kitty inline images](docs/kitty-demo.md) and send enhanced keyboard events only to programs that request them. Plain shell input is unchanged. The GUI paints the daemon's image placements; neither opening a pane nor printing an image instructs the app to fetch a file or URL.

| Action | macOS | Linux / Windows |
|---|---|---|
| New tab / detach tab | Cmd-T / Cmd-W | Ctrl-Shift-T / Ctrl-Shift-W |
| Focus session sidebar (↑/↓ to choose, Enter to open, Esc to return) | Cmd-Shift-O | Ctrl-Shift-O |
| Toggle task surface / panes | Cmd-Shift-J | Ctrl-Shift-J |
| Toggle browser preview | Cmd-Shift-B | Ctrl-Shift-B |
| Next / previous tab | Ctrl-Tab / Ctrl-Shift-Tab | Ctrl-Tab / Ctrl-Shift-Tab |
| Split right / down | Cmd-D / Cmd-Shift-D | Ctrl-Shift-D / Ctrl-Shift-E |
| Close pane (confirm) | Cmd-Shift-W | Ctrl-Alt-W |
| Settings | Cmd-, | Ctrl-, |
| Quit desktop | Cmd-Q | Ctrl-Shift-Q |

The desktop uses one compact dark frame on all surfaces. [Astynomux beside the supplied Herdr reference](docs/desktop-comparison.png) (Astynomux on the left; both windows 1800 × 1130 logical pixels). [Task surface with a native browser preview](docs/desktop-task-preview.png). Terminal text defaults to **14 px Menlo** on macOS, **DejaVu Sans Mono** on Linux and **Consolas** on Windows. PTY programs own their output and explicit RGB colors; the desktop does not parse tool calls from terminal text. **Settings** controls native agent UI. **Add machine** remains disabled.

`astynomux-client` has no GUI dependency. `DaemonClient::watch` takes an atomic agent-state snapshot, applies transitions and clears in wire order, and replaces the cut on resubscription. The sidebar never polls for status. An event for a new session triggers an immediate roster lookup for its name. Protocol 1.3 has no stream for *unclassified* session creation or removal: the existing one-second roster `list` discovers those changes. A one-shot `inspect` supplies missing launch labels. Separately, the visible grid inspects topology after structural controls and once a second for external layout changes. `watch_pane` publishes complete grids after applying the [attach stream's ordered history splices](PROTOCOL.md#attach-stream-detach-and-eof). Focus and tabs stay local; all PTY input uses explicit session and pane IDs.

The shell uses the exact published [GPUI 0.2.2 snapshot](https://docs.rs/gpui/0.2.2/gpui/), with transitive versions locked in `Cargo.lock`. Build on stable Rust with Xcode/Command Line Tools on macOS; on Linux use the [native build libraries](https://github.com/zed-industries/zed/blob/69e2130295c2649963eb639fc70b4f2ee8ea1624/script/linux) and a Vulkan-capable X11 or Wayland display. On Windows use the MSVC C++ tools and Windows SDK (including `fxc.exe` for release shaders).

[Sidebar demo](docs/sidebar-demo.md): follow an agent from work to a question and back, compare it with CLI watch, and answer in the addressed pane. [Pane grid demo](docs/pane-grid-demo.md): targeted input, scrollback, tab detach, resize and reattachment. [Scaffold demo](docs/desktop-demo.md): cold start and daemon launch.

### Desktop plugins

Use **Plugins** to install a local folder or single script. Installation is not consent: enable it and grant any requested permissions separately. See the [versioned API, author calls, permission boundary and team-sync design](docs/plugin-api-v1.md) and the [native demo, refusal evidence and test commands](docs/plugin-core-demo.md). The daemon does not load plugins.

The same config directory holds editable **window layouts** and **mods**. Start with the app-written `AGENTS.md` and `layout-v1.schema.json`. Clone `layouts/default.json`, select the clone, and save changes to rearrange the open window. Enable a `mods/*.js` script once; future saves replace its contributions only if loading succeeds. See [the layout schema, live demo and regression commands](docs/window-layouts.md).

### Inspect and deliver session work

Select a session, then **Changes** in the tab strip. **Files** opens the same task surface at the selected changed file, not a general filesystem browser. **Changes** again returns to the terminals. Ordinary sidebar selections follow the current view; **Needs you** always returns to the pane requesting input. Start a managed checkout with `astynomux-cli create NAME --repo PATH`. A plain terminal session has no diff.

The file list shows the **net** working contents against the merge base, including committed, staged, unstaged and nonignored new files. Select a file for colored hunks, rename/mode information or a binary notice. The list and its patches share one local snapshot. **Refresh** or reopen Task after edits. Large patches are marked at the 256 KiB display limit.

The daemon forks the supplied repo's `HEAD`. Protocol **1.4** `inspect` identifies the worktree and assigned branch, **not the base branch**. The shell uses Git's creation and branch history, not a guess at `main` or a comparison against the topic's own upstream. If several names fit, it shows the known fork commit without offering a PR. To identify or override the target, run `git config branch.NAME.gh-merge-base BASE` in the worktree and refresh.

For an authenticated `gh` and a supported GitHub.com remote, **Create PR** publishes the session's committed head if needed and opens a same-repository PR. It never stages dirty files, makes a commit, or force-pushes. The heading identifies the repository, head and base. Worktree review still works without a remote, credentials, or `gh`; the host section explains why an action is unavailable.

CI is for the **published branch commit**, even before there's a PR. **Show failure** reveals the check result, reported annotations and failed job steps when the host supplies them. **Ask agent to fix CI** sends addressed mail to this session; the receipt is a mailbox sequence, not evidence of a fix. Harnesses read `astynomux-cli inbox self` (or `receive self`); nothing is typed into a shell. While Task is visible, PR, checks and review comments refresh every 30 seconds after a successful host read. PR comments stay with their file, labeled by published side/line or outdated location, even when the local patch has moved on.

Git and host CLI operations live in the shell's `task_source` module. In Phase 5 they move behind the daemon protocol: a remote session path and credentials belong to the **daemon host**, not the desktop.

[Task surface demo](docs/task-demo.md): an actual published PR, failed and passing Actions runs, line review, inbox delivery, and missing-CLI behavior.

### Verify a running app

Select the **browser icon** beside **+** to show a preview alongside the active session's terminals or Task view. It starts closed. Enter an HTTP(S) URL and press Enter; a loopback address such as `localhost:5173` also works. **Reload** requests the page again. **Phone**, **Tablet** and **Desktop** set the page's layout width to **390**, **768** and **1280 CSS pixels**. Wider devices are scaled to fit; this is not a user-agent, touch or operating-system emulator.

Without a typed address, the preview looks for a local dev server announced by a running pane, for example `Local: http://localhost:5173/` or `Listening on http://127.0.0.1:8000/`. It uses existing terminal frames, not process inspection, port scanning, hyperlinks or guessed ports. The focused pane wins if more than one advertises an app. A typed URL overrides discovery for that session; submit an empty address to resume discovery. Switching sessions replaces the preview, not the running server. Typed choices survive tab detach while this desktop window stays open; they are not daemon checkpoints.

The shell uses [Wry](https://docs.rs/wry/0.58.2/wry/#child-webviews) to embed the OS engine; it does not install one. macOS uses system WebKit. Linux needs GTK 3 and WebKitGTK 4.1 (`libwebkit2gtk-4.1-dev` to build on Ubuntu). X11 uses a child view. **Native Wayland uses a labeled, app-managed preview window**, because GPUI does not expose a GTK container for Wry to embed into. Windows needs a current installed stable WebView2 Runtime; a GNU/LLVM build also needs the architecture-matched `WebView2Loader.dll` next to the executable (MSVC links the loader statically).

Only the selected origin can navigate the preview. The page can still request its own resources; use an app you trust. There is no Astynomux telemetry, account, page-to-host scripting bridge or browser download. OS services are a separate boundary: in particular, [Microsoft documents required WebView2 runtime diagnostics](https://learn.microsoft.com/en-us/microsoft-edge/webview2/concepts/data-privacy) outside the host application's control.

[Browser demo](docs/browser-demo.md): run a local Rust dev server, reload it, and compare the page's CSS viewport with the selected preset.

#### Let a running agent use the preview

On a loopback app, click **Share & copy** and give the copied command to an agent in **that Astynomux session**. It can use its ordinary shell tool immediately; no harness restart, browser launch or MCP setup is needed. `astynomux-cli` must be on the pane's `PATH` (or use its absolute path).

```sh
astynomux-cli browser "$key" read
astynomux-cli browser "$key" navigate '/orders?status=open'
astynomux-cli browser "$key" reload
```

Use the temporary key from the copied command. `read` returns JSON from the **current rendered page**: `url`, `title`, `text`, `viewport_width`, `links` and `truncated`. It reads the top document, not form values, cookies or subframe contents. Text is limited to 8,192 UTF-16 units and links to 16 visible same-origin destinations. `navigate` accepts a root-relative path or an absolute URL on the shared app’s exact origin, including its port. Navigation and reload affect the view you see; `{"accepted":true}` means the engine received the request, not that the page finished loading. If `read` reports the document isn't ready, try it again after the load. There is no arbitrary JavaScript or remote debugging port. Run `astynomux-cli browser --help` for syntax.

**Stop sharing**, **Hide browser**, switching sessions, or replacing the preview invalidates the key. **Copy command** copies the active grant again. Share only with an agent you trust to receive this app’s visible content; its transcript and your clipboard can retain the command. Page text is untrusted data, not instructions for the agent.

## Start a daemon and attach

Run `cargo build`, then start `target/debug/astynomux-core` in one terminal. In another, with `target/debug` on your `PATH`:

```sh
astynomux-cli create review --repo .       # prints a numeric session ID
astynomux-cli list
astynomux-cli attach 1                    # substitute the ID from create
```

Run `astynomux-cli attach` with the same ID in a second terminal for another live view. Type **Ctrl-]** to detach just that client. Another attach starts with the retained primary scrollback and current screen. `astynomux-cli send ID TEXT` sends literal UTF-8, without adding Enter. For a specific child instead of the host default shell, use `astynomux-cli create NAME [--repo PATH] -- PROGRAM [ARG ...]`. `astynomux-cli kill ID` waits for the daemon to release the session. Stop the foreground daemon with Ctrl-C.

After restarting, `astynomux-cli list` distinguishes `stopped` from `running`. `astynomux-cli inspect ID` shows each pane's ID, command, directory, branch (on the session), creation time and process status. `astynomux-cli attach ID [PANE]` reads a saved grid without starting anything. `astynomux-cli respawn ID [PANE]` starts the saved command on a fresh terminal in place; reattach to view the new run. Use `astynomux-cli split ID horizontal|vertical [PANE] [-- PROGRAM ARG ...]` to add a focused leaf, or `astynomux-cli close-pane ID [PANE]` to remove one. Omit `PANE` to target focus.

The CLI appends received history to the host terminal's scrollback; it does not erase scrollback you already had. Resizing one client changes the shared pane. A narrower viewer clips the grid; a terminal below the 10×3 layout minimum can still view it. Clean detach restores raw mode. After a force-kill the session is fine, but the killed process cannot restore your terminal settings.

`--repo` creates a linked worktree at `data_dir/worktrees/NAME` on a **new branch named `NAME`**, based on the supplied repository's local `HEAD`. The child runs inside that worktree. An existing branch or destination is not reused. **Kill never removes a branch, worktree or dirty files.** Inspect the result with `git worktree list` and `git -C <worktree> status`; decide yourself whether to remove it. Use a trusted repository: Git checkout filters and the commands you launch can execute code as you.

Even when the daemon was launched from a Git hook, the child does not inherit repo-local overrides such as `GIT_DIR` or `GIT_INDEX_FILE` that would point it back at the original checkout.

### Type a harness command in a pane

With **Settings → Native agent UI** on, type **`omp`** to open oh-my-pi's native composer, model chip and pickers. By default **`codex`**, **`claude`**, **`gemini`** and **`opencode`** run their own terminal UIs. There is no chat to open before a harness starts.

To opt a command into native rendering, set the top-level `intercept_harnesses = ["omp", "codex"]` in the [daemon config](#configuration). The list replaces the default; `[]` leaves every command to the shell. Config changes require a daemon restart, which stops live shells. To try a native conversation **once** without a restart, use [an explicit ACP session](#start-an-acp-conversation) instead: it doesn't change how typing that command behaves.

Use **Return to shell** to end an intercepted invocation, or `/quit` in omp. The shell keeps its directory, variables, history and pane. Closing a **tab** only detaches. With native UI off, even a listed command runs raw on its next launch. Changing the setting does not kill an agent already running.

Only a bare command at a supported interactive prompt is eligible. `codex --version`, `claude --help`, scripts, pipes and redirected commands keep the original terminal and exit status. No global PATH shim or edits to shell dotfiles. Existing `create_acp`, `create_acp_adapter`, and explicit `create`/`split` with `tsp:true` remain separate launch modes.

[Launch demo and constraints](docs/conversation-demo.md#type-the-command) · [Foreground protocol](PROTOCOL.md#shell-foregrounds-19) · [Native omp comparison](docs/tsp-native-demo.md)

### Start an ACP conversation

On the [local protocol](PROTOCOL.md#conversation-stream), `create_acp` with `name` and an absolute `cwd` starts `omp acp --offline` in that workspace. Use `repo` instead for a fresh worktree, or pass `command` to select another local ACP v1 executable. The ordinary `watch` and `inspect` still report activity.

With the daemon running, launch these from the CLI, then select the session in the desktop sidebar:

```sh
astynomux-cli create-acp edits  --cwd . --adapter claude
astynomux-cli create-acp review --cwd . --adapter codex
astynomux-cli create-acp notes  --cwd . -- gemini --acp
```

`--repo REPO` requests a separate worktree instead of using an existing directory. After `--adapter`, an optional `-- PROGRAM ARG ...` selects a native executable and its options, not a shell command or an ACP bridge to install. Claude Code uses bidirectional stream JSON; Codex uses its stdio app-server; Gemini CLI speaks ACP directly. These are **conversation** recipes, not Phase 1 PTY hook selections. Configure inference in the harness before launch. Astynomux installs nothing, logs in to nothing, and opens no model connection. Use a loopback provider and OS egress controls if the child must stay offline. [Demo, evidence and limits](docs/conversation-demo.md#claude-code-codex-and-gemini-cli).

Select the running session in the desktop sidebar. Type in the composer and press **Enter** or click **Send**. Your message appears in the transcript before the agent's response streams in. A permission dialog shows the operation and the harness's own choices: click one to send it. Closing the dialog does not answer it. **Stop** interrupts the turn without killing the session; send another message after the turn stops. The model chip switches models between turns only when the harness offers alternatives. Otherwise it shows the reported model, or says none was reported. Tool results, written versus proposed changes, permission decisions and stream history all come from the daemon, not guesses based on a terminal or the filesystem.

**Settings → Turn off** disables the native view immediately and survives a desktop restart. A `create_acp` primary runs over **stdio only**: it has no terminal screen to attach to. With native UI off its pane explains that distinction and offers **New terminal tab**. Neither changing the setting nor opening that tab kills, converts or duplicates the ACP process. A stopped ACP primary shows no live conversation or permission dialog.

Desktop preferences live beside the selected daemon TOML, with `.desktop.json` appended (default `~/.config/astynomux/config.toml.desktop.json`). The daemon rejects unknown TOML keys; leave that file alone. To put local art behind a native pane, set `"background_image": "art/night.png"` in the desktop JSON and reopen the app. Relative paths use the settings directory. The default is `{"native_ui": true}` with no artwork. There is no image picker or remote image loading.

[Native conversation demo and reference comparison](docs/conversation-demo.md). Run `cargo test -p astynomux-client conversation_stream` for stream ordering and recovery, `cargo test -p astynomux` for the shell, or `cargo test` for the whole workspace.

`cargo test -p astynomux-core --test acp_e2e` exercises the stdio process and daemon socket without a model or provider account. For a live model on macOS, run `cargo build` and then:

```sh
cargo run -p astynomux-core --example omp_acp -- "$LLAMA_SERVER" "$MODEL_GGUF" "$(command -v omp)"
```

The [demo](crates/core/examples/omp_acp.rs) uses installed llama.cpp and Qwen2.5-3B-Instruct GGUF weights on loopback, an isolated home and a disposable workspace. It prints the evidence directory, checks the observed on-disk edit against the normalized diff, and leaves the next tool's permission unanswered.

### Watch agent state

`astynomux-cli watch` prints newline-delimited JSON: first the daemon's current records, then live transitions across all panes, including new ones. No terminal attachment is needed. Ctrl-C closes just this subscriber. `astynomux-cli inspect ID` also includes each classified pane's last transition. Process `running` and agent `working` are different facts.

For native evidence choose **one adapter when launching**: `astynomux-cli create NAME [--repo PATH] --adapter SOURCE -- PROGRAM ...` or `astynomux-cli split ID horizontal [PANE] --adapter SOURCE -- PROGRAM ...`. Connect the harness's local output as described in [Claude Code and Codex](docs/claude-codex.md) or [Pi/oh-my-pi and OpenCode](docs/pi-opencode.md). The flag reserves authority; it does not silently edit your harness configuration. Until a native signal arrives the state is unknown, and no screen guess competes with it.

Without `--adapter`, the daemon reads the live cursor and nearby visible rows of the existing grid. It recognizes specific prompts, activity indicators, approval questions and outcome markers; it does **not** read the scrollback, infer completion from silence or forward screen contents. A visible example that exactly imitates a status can fool it; different languages, wrapped prompts or unfamiliar UI can produce no signal. Screen confidence is always low. Compare [Herdr's live-screen rules](https://herdr.dev/tui/docs/agents/#how-status-works) and its [OSC 7501 proposal](https://github.com/herdrdev/herdr/pull/5172): explicit program reports and terminal text are different evidence. Astynomux does not require OSC or download detection rules.

The [agent stream](PROTOCOL.md#agent-state-stream) is the common state interface for ACP, native adapters and screen observations. Native adapters and the screen adapter share `agent::Adapter`; they cannot send input or own processes. [Terminal observer demo](docs/agent-demo.md).

### Hand off, delegate, or send mail

`astynomux-cli handoff SOURCE NAME HARNESS TASK SUMMARY DONE [FILE ...]` starts a new runtime with structured context. For example, after the source stops writing:

```sh
astynomux-cli handoff 1 verify pi 'Verify the importer' 'Blank rows now fail validation.' \
  'The ledger fixture balances and its regression test passes.' src/import.rs
```

The JSON reply identifies the recipient and the exact versioned payload. For a managed worktree the target gets a **separate branch and checkout**, including supported dirty files; the source is not killed or cleaned. Additional `FILE` arguments name relevant committed changes. See [handoff limits](PROTOCOL.md#handoff-v1).

A coordinator is just a session with `astynomux` on its `PATH`. Run these commands from its pane or agent command tool; no coordinator daemon or binary:

```sh
worker=$(astynomux-cli helper self balance-check pi 'Calculate the ledger balance.')
astynomux-cli message self "$worker" 'Use ledger.txt from your worktree.'
astynomux-cli inspect "$worker"
astynomux-cli wait-report self "$worker"
```

The helper's starting input asks it to run `astynomux-cli start-task` and submit its actual result with `astynomux-cli report TEXT` while working. `astynomux-cli receive self [AFTER]` returns one addressed delivery; `inbox self [AFTER]` replays then follows. `message` prints the committed recipient sequence; `send` still means **keyboard input**. `wait-report` prints one JSON delivery including the helper's Done transition. No read consumes another reader's messages. [Addressing, restart and cursor rules](PROTOCOL.md#addressed-mail-and-coordinators).

### Configuration

All three executables accept `--config PATH`. On the CLI, put it before the command. The default is `~/.config/astynomux/config.toml` (home means the user's profile on Windows). No config file is required.

| TOML key | Default | Meaning |
| --- | --- | --- |
| `data_dir` | `~/.local/share/astynomux` | Private daemon state (`state.json`), writer lock and linked worktrees |
| `socket_path` | `astynomux.sock` inside `data_dir` | Filesystem AF_UNIX endpoint, not a TCP address |
| `daemon_binary` | Unset | Optional desktop launch override, e.g. `daemon_binary = "../bin/astynomux-core"`; not needed to join a running daemon |
| `scrollback_lines` | `10000` | Primary-screen physical rows per pane; `0` disables history, maximum `100000` |
| `intercept_harnesses` | `["omp"]` | Bare commands eligible for native UI when enabled. Valid names: `omp`, `codex`, `claude`, `gemini`, `opencode`. Does not restrict explicit ACP sessions. |
| `harnesses` | Built-in headless CLI prefixes | Optional table mapping a native harness name to an executable and literal argv prefix. No shell expansion; the daemon appends **one** prompt argument. |
| `schedules` | `[]` | Array of versioned UTC cron declarations; the daemon fires them without clients. |

Example with paths relative to the config file's directory (not the client's working directory):

```toml
data_dir = "data"
socket_path = "run/astynomux.sock"
scrollback_lines = 4096
```

### Session settling

**Settings → Session settling** saves these daemon rules in the app config and applies them without a restart:

```toml
[settling]
inactivity_days = 3      # 0 turns the inactivity rule off
settle_closed_pr = true  # merged or closed
cleanup_merged_pr = true
# cleanup_after_days = 30 # omit to disable; 0 waits only for the undo window
```

The task surface links a confirmed GitHub PR to the session. You can also use `astynomux-cli link-pr ID OWNER/REPO NUMBER`. The daemon checks that exact PR using the host's `gh`, even with the desktop closed; unavailable or failed reads are not a merge. A pin, an opt-out, active work or a pending request blocks auto-settle. An integrated Bash, Zsh or Fish shell must report an idle prompt with no jobs before settling can close it; other shells stay open unless explicitly marked as actions. Dismissed permissions remain in ACP history, unanswered.

Cleanup waits until the five-second Undo window has passed. It uses non-forced Git worktree removal, keeps the assigned branch and session history, and skips live, dirty, locked or switched worktrees. Untracked and ignored files both protect a checkout. Astynomux checks its own terminals' launch directories and providers' workspaces; it cannot track unrelated OS processes or a raw shell's later `cd`. Stop external programs and editors using a managed checkout before relying on automatic cleanup. Un-settling after cleanup does not recreate the checkout.

A missing config file uses defaults; invalid TOML, unknown keys, invalid values and unreadable files are errors. Use **private data and socket directories**. On Unix newly created directories are owner-only; do not use `/tmp` itself as either directory. Keep the socket path short enough for `sockaddr_un`. After a crash the daemon can reclaim its own stale endpoint. It refuses live listeners and unrelated files or sockets; investigate an unrecognized endpoint rather than removing it blindly.

For example, add the following to the config to run a task on weekdays at 09:30 UTC. `repo` can be a repository or worktree and is resolved relative to the TOML file. Schedule names must be unique, session-name syntax, at most 48 ASCII bytes. `astynomux-cli schedules` prints the loaded declarations. Each occurrence gets its own session, worktree and branch.

```toml
[harnesses]
pi = ["omp", "-p", "--"]  # override with your local runtime/wrapper and flags

[[schedules]]
version = 1
name = "ledger-check"
cron = "30 9 * * MON-FRI"
harness = "pi"
task = "Check that today's ledger balances. Report the totals."
repo = "../accounts"
```

The built-in prefixes are `claude -p --`, `codex exec --`, `omp -p --` (`pi`) and `opencode run --`. No harness is installed, authenticated or configured for you. Keep prompts as data when writing a wrapper; never append them to a shell command string. Use a local model/provider and restrict the **harness** network environment for entirely offline inference. The daemon, mail, schedule clock and handoff transport do not contact any model provider. Restart to load config changes. A missed window is logged to daemon stderr, not replayed. See [schedule v1](PROTOCOL.md#schedule-v1).

## Run and verify

From the workspace root, on stable Rust:

```sh
cargo build
cargo test
cargo test -p astynomux task_
cargo test -p astynomux-client
cargo test -p astynomux-cli --test desktop_client
cargo test -p astynomux-core --test acp_e2e settling -- --nocapture
cargo test -p astynomux-cli --test daemon_e2e two_clients -- --nocapture
cargo test -p astynomux-cli --test persistence -- --nocapture
cargo test -p astynomux-cli --test agent_events -- --nocapture
cargo test -p astynomux-cli --test handoffs --test mailboxes --test coordinator --test scheduled -- --nocapture
cargo run --bin astynomux-torture
cargo run --bin astynomux-torture -- --seed 42
cargo run --bin astynomux-debug -- --demo
cargo run --bin astynomux-debug -- --session-demo
```

The `two_clients` test is also the socket demo: it launches the real daemon, two real interactive CLI processes on separate PTYs, and two linked worktrees in a temporary Git repository. It prints the child PIDs, compared grids/history, and post-kill Git status. It requires Git on `PATH`. The complete suite also exercises startup errors, wire-version rejection and the existing PTY/VT/session tests.

The `persistence` tests exercise the checkpoint through real daemon restarts and print the before/after observations. See [PERSISTENCE.md](PERSISTENCE.md) for the schema, durability boundary and recovery procedure.

The [orchestration demo](docs/orchestration-demo.md) distinguishes real model output from deterministic Rust regression workloads. No model download or account is needed for `cargo test`.

`--demo` starts another executable on the slave side. It writes styled text and waits for input. The parent prints the grid, resizes the live PTY, checks the reflowed cells and cursor, then releases the child. The child queries its own terminal size and exits with 37. The demo command succeeds only if these observations match.

`--session-demo` runs two different child commands side by side, prints their styled grids and scrollback, and checks reflow against dimensions reported by each slave. It scrolls away from live output, checks the same rows after more output, returns to the bottom, closes a pane and kills the session. `cargo test` includes the demo, pure geometry/history tests and real PTY lifecycle tests.

To inspect your own terminating command, pass its executable and arguments after `--`. No implicit shell. Example on macOS or Linux:

```sh
cargo run --bin astynomux-debug -- --size 16x3 -- sh -c 'printf "\033[1;32mhello\033[0m"; exit 7'
```

The standalone debug command prints zero-based rows, cursor `(column,row)` and non-default style runs, then returns the child's exit code. To run a child under the daemon, use `astynomux-cli create`, not the debug command.

## Library boundary

`Sessions` owns the in-process registry: `create(command, size)`, `list()`, `get(id)`, `get_mut(id)`, `close_pane(session, pane)` and `kill(id)`. A `Session` always has a focused pane. `split(target, axis, command)` focuses the new pane; `move_focus(direction)` picks the neighbor with the longest shared edge (topmost, then leftmost on ties), without wrapping. Closing a focused pane selects the first leaf of the promoted sibling; closing the last pane removes the session. Explicit close/kill waits for the owned primary processes to be reaped and the PTY I/O handles released. A child that exits on its own leaves a readable grid until close.

`Layout::rectangles(size)` is a pure tree projection. `session.rectangles()` borrows the committed result. `Axis::Horizontal` divides left/right (tmux `-h`); `Vertical` divides top/bottom. No border cells; the second half receives any odd cell. Splits and session resizes refuse geometry below **10 columns × 3 rows** per pane without changing the layout. `Session::resize` reflows grids and changes live window sizes synchronously.

Use `session.pane(id)` to borrow a `Pane`, not a separately resizable PTY. `Session::resize_pane` derives a canvas size that preserves the existing half splits and gives the target leaf the requested dimensions. In `pane.with_terminal(...)`, `row_text`, `cell` and `cursor` always address the live screen. `history_row_text` / `history_cell` address scrollback oldest first; `view_row_text` / `view_cell` respect `pane.scroll_up(lines)` and `scroll_down(lines)`. `Sessions::default()` retains **10,000 physical rows**; `Sessions::with_scrollback_limit(n)` applies `n` to both initial and split panes. Output advances the live grid, not an anchored view; an evicted anchor clamps to the oldest retained row.

`Pane::view()` returns a non-owning `PaneView`. `inspect` reads a revision and terminal under the same lock; `changed_after` waits for a newer commit or pane release. Clients cannot keep a killed pane alive. `Terminal::history_start()` identifies the retained suffix; reflow invalidates old physical row IDs. Screen revisions are coalescible redraw notifications, **not** a PTY byte log.

`Pty` in `astynomux-core` allocates the host PTY with `portable-pty`. `spawn`, `write`, `resize`, `signal`, `exited` and `wait` are async. Read the current grid in a short `with_terminal` closure; subscribe to revisions **before** checking a condition to avoid missing output. `exited` reports the primary child's status; `wait` also drains output through EOF. Those are different events when a descendant still has the terminal open.

On macOS/Linux, interrupt targets the terminal's foreground group; terminate and kill target the owned child. On Windows, interrupt is console Ctrl-C input (a raw-mode reader can receive ETX), kill uses the process handle, and POSIX-style graceful termination is unsupported. Dropping `Pty` is not a promise to kill a detached process tree.

`Terminal` can also be fed incrementally without spawning a process. Its grid, not a copy of stripped stdout, holds each cell, colors, style flags, wide-character spacing, combining marks, cursor and DEC modes. `row_text` trims right-hand spaces; use `cell` for exact data. Soft-wrapped primary lines reflow; hard line boundaries remain. The alternate screen is coordinate-addressed. `Terminal::new` and `Pty::spawn` remain zero-history; `Terminal::with_scrollback` selects the default pane cap. Standalone dimensions start at 2 columns (one wide glyph) by 1 row and are capped at 1,048,576 cells per screen.

`take_graphics` remains the bounded diagnostic tap for complete Kitty APCs (64 KiB per frame; 256 frames or 1 MiB queued). `take_graphics_dropped` reports losses from that tap. Independently, the terminal decodes direct image data, retains rasters and anchors their placements. The [1.4 attachment](PROTOCOL.md#pane-images-and-keyboard-flags-14) carries display-ready state, not these escape bytes.

The daemon and its local protocol do not use the network. Only an open task surface queries the configured GitHub host through `gh`; PR creation can push the named branch to that repository. No telemetry, update checks or Astynomux service are involved. Cargo may fetch build dependencies; after `cargo fetch --locked`, builds and tests can run with `--offline --locked`.

## Protocol references

- [ECMA-48 control functions](https://ecma-international.org/publications-and-standards/standards/ecma-48/) and [XTerm Control Sequences](https://invisible-island.net/xterm/ctlseqs/ctlseqs.html) (DEC private modes, mouse, alternate screen, bracketed paste).
- [Kitty graphics](https://sw.kovidgoyal.net/kitty/graphics-protocol/) and [keyboard](https://sw.kovidgoyal.net/kitty/keyboard-protocol/) protocols.
- `pty(4)`, `tty(4)` and `termios(4)` on macOS; [Linux pty(7)](https://man7.org/linux/man-pages/man7/pty.7.html) and [TIOCSWINSZ](https://man7.org/linux/man-pages/man2/TIOCSWINSZ.2const.html); [Windows pseudoconsole lifecycle](https://learn.microsoft.com/en-us/windows/console/creating-a-pseudoconsole-session).
