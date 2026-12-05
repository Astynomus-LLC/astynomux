# Browser pane: verify the running app

![Phone preset in the macOS window, beside an interactive omp and its session’s dev-server log](browser-phone.png)

## Try it

From the workspace root:

```sh
cargo build
cargo build -p astynomux --example preview_server
target/debug/astynomux
```

1. In a session with an agent, choose **Split down**. In the new terminal run the **absolute path** to `target/debug/examples/preview_server` (`.exe` on Windows). The [Rust example](../crates/desktop/examples/preview_server.rs) listens on an ephemeral loopback port and prints `Local: http://127.0.0.1:…/`. It has no external assets or JavaScript.
2. Click **Browser**. The terminal remains visible. Without a recognized server announcement, enter an address such as `localhost:5173` and press Enter. A typed destination takes precedence in that session. **Hide browser** releases the native view, not the terminal or the server.
3. Click **Reload**, then **Phone**, **Tablet**, **Desktop**. The page shows the response number and its responsive layout. The server logs a new `GET /` on reload. Each CSS width match requests a labeled resource: e.g. `CSS match: 390?load=2` means the page itself matched `@media (width: 390px)` on response 2, not that the toolbar changed its label. The presets control layout width, not device identity or touch emulation.
4. For a live-edit check, start the same example with `/absolute/path/to/index.html` as its argument, edit that file and click **Reload**. It reads the file anew for each page request. A real app’s own dev server works the same way; no Astynomux integration is required.

## What ran

| Backend | Observed in the shipping desktop |
|---|---|
| macOS arm64 / WKWebView | An AppKit child view appeared beside `omp`, not in another window. [Desktop after Reload](browser-desktop.png): response **4 → 5**. Read-only inspection of the live page returned `window.innerWidth` **1280 → 390 → 768**; the server logged the matching CSS requests on response **5**, without another document load. Phone stacked the two cards. |
| Ubuntu 24.04 arm64 / WebKitGTK, X11 | [Tablet in the GPUI window](browser-x11.png). Openbox/Xvfb: response **1 → 2**; the server observed **1280, 390, 768** on response 2. `xwininfo` showed the 412 × 521 native child at `(568,99)` inside Astynomux. **Hide browser** left zero children and the session still running. |
| Native Wayland / WebKitGTK | **Managed-window fallback, not in-pane embedding.** [Weston capture](browser-wayland.png). The compositor placed a GTK window titled **Astynomux — Browser preview**. Closing it left the shell open. **Reload** presented it again and served response **2**; Phone and Tablet matched **390** and **768** CSS pixels. Hiding the browser removed the companion. |
| Windows x86-64 / WebView2 | The GNU/LLVM cross-build linked the desktop GUI, CLI and daemon. The GUI imports `WebView2Loader.dll`; that target needs the architecture-matched loader beside the executable and the installed WebView2 Runtime. **No native Windows window, WebView2 navigation, or ConPTY run was verified here.** |

Additional macOS checks used AppKit events on the real shell; ScreenCaptureKit captured only its own window. An unknown session started without a WKWebView. Typing a different port and query in it, switching away and back, and detaching/reattaching its tab restored that destination, not its neighbor’s. A local HTML form accepted typing and submission; Reload then displayed an edit from disk. Clicking a cross-origin link and a pop-up did not navigate or request the other server. Clicking back into the agent let it receive a keystroke. Closing and reopening the desktop left the same daemon and both `omp` PIDs running.

## Use the same viewport from an agent

With the local preview open, choose **Share & copy**. Give the copied `astynomux-cli browser … read` command to a running agent in the same Astynomux session. Change the last argument to `navigate '/?check=1'` or `reload`. The Rust example above accepts that query; `read` shows it in `url`. **Stop sharing** and run the original command again: it exits nonzero. [Usage and scope](../README.md#let-a-running-agent-use-the-preview).

[Running omp alongside the page it navigated and read](browser-agent-tools.png). In the macOS run, an already-running, network-restricted `omp` used its shell-command mode to navigate to `/details?order=42`. Its output included **Order 42**, **Stock on hand: 37 · response 8**, and **Back to inventory**, from the same WKWebView shown on the right. This exercised the harness’s shell, not model inference.

In the same fixture, `read` returned a heading set by client-side JavaScript, not the original HTML placeholder. Form values, a hidden link and a nested frame’s text were absent. During a slow navigation, `read` reported **document not ready** instead of returning the previous page. Reload picked up an edited stock count; a fragment-only navigation and a truncated Unicode page were also read successfully. A second session, a different port, and keys tried after stop, hide, tab switch or address replacement were rejected.

The control channel is a temporary, private filesystem socket, not a new daemon command, TCP service or browser scripting bridge. A key grants this session’s local processes access to the one shared view; it is not proof of an individual agent’s identity. The URL bar remains the session’s launch address. Use `read.url` for the actual document after a link or tool navigation.

## Integration and limits

- The repository’s [protocol](../PROTOCOL.md) is **1.4**, not 1.2. `SessionDetails` has worktree and terminal layout information but no running-app URL. No wire field, daemon dependency, or browser-shaped PTY leaf was added. The shell reads recognized **loopback server announcements** from existing `watch_pane` grid snapshots; it does not follow arbitrary links in output, scan ports or guess a server from a worktree. Unrecognized announcements need a typed URL.
- The browser is a shell view beside the active session’s grid or Task surface. `BrowserPane` takes an optional URL and emits an address submission. The owning workspace retains typed destinations per live session, including across tab detach, **not across desktop restarts**. Only the visible preview has a native host. Its URL bar is the session’s launch address; same-origin interactions can navigate within the loaded app.
- GPUI stays at **0.2.2**. [Wry’s child-window API](https://docs.rs/wry/0.58.2/wry/struct.WebViewBuilder.html#method.build_as_child) attaches to the native parent on macOS/Windows. On X11 the pinned GPUI backend does not implement the public raw window handle; the shell identifies its own marked X window and embeds there. On native Wayland Wry needs a GTK container; GPUI owns a `wl_surface` on a separate connection, not a GTK widget. The fallback is labeled **Window** in the shell and shares its URL, reload and preset controls. The compositor owns window placement.
- **No engine bundled.** On macOS the debug desktop executable went from **45,593,400 to 50,291,544 bytes** (+4.48 MiB, same build profile). `otool -L` resolves WebKit to `/System/Library/Frameworks/WebKit.framework`; Linux `ldd` resolves the system `libwebkit2gtk-4.1` and JavaScriptCore. Wry appears under the desktop crate, not `astynomux-core`. Astynomux does not download a runtime, start an external browser or manage the OS engine’s helper processes.
- No Astynomux telemetry or home endpoint. The selected page can load its own resources; this viewport is not a network sandbox. Windows disables SmartScreen and crash reporting for the preview. [Microsoft documents required WebView2 diagnostic data](https://learn.microsoft.com/en-us/microsoft-edge/webview2/concepts/data-privacy); zero OS-runtime traffic is not a guarantee the shell can make.

## Tests and Phase 2 status

`cargo fmt --all -- --check`, `cargo build` and `cargo test` passed. At the original pane delivery, the workspace including Phase 1 had **239 passed, 0 failed, 9 existing helper workloads ignored** on both macOS and Ubuntu arm64. After adding agent tools, **247 passed, 0 failed, 9 ignored** on macOS arm64. The updated Windows x86-64 GUI and CLI cross-linked; the new tool flow was not runtime-tested on Windows or Linux. On Unix, use `(umask 077; cargo test)` on hosts with a group-writable login umask.

Focused tool tests: `cargo test -p astynomux browser::native::agent`, `cargo test -p astynomux-client --lib browser_tools`, and `cargo test -p astynomux-cli --test browser_tools`. These cover navigation fences, snapshot bounds, grant revocation, malformed input and real CLI/socket routing. Native rendering and agent use are verified by the interactive run above.

**Phase 2:** the functional items in [§5](phase0-spec.md#5-phases-and-acceptance-bars) are demonstrated on macOS, together with the earlier [two-agent reattach](pane-grid-demo.md), [sidebar](sidebar-demo.md), [Kitty graphics and keyboard](kitty-demo.md) and [diff/PR/CI](task-demo.md) demos. The default window still opens without a browser. The spec reserves visual sign-off for first-time-user review; that review and native Windows runtime verification are not claimed complete. No Phase 3 renderer is part of this change.
