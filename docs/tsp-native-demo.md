# Native omp in a terminal pane

[Astynomux and Tern, side by side: composer and model picker](tsp-comparison.png) · [Live edit and committed model](tsp-live.png) · [Four terminal fallback states](tsp-fallback.png) · [ACP control](tsp-acp.png)

[Native text layout: same-tree before/after captures and replay](tsp-layout-demo.md)

The comparison uses actual 1160 × 800 logical-pixel windows: Astynomux on Ubuntu/X11 and Tern 0.9.40 on macOS, both running **omp 19.4.3** with the same two local model descriptors. No new reference image was attached to this prompt; the Tern captures are from a separate, freshly launched Tern instance. The comparison scales its Retina captures to the same logical size. No controls or picker results were drawn into the screenshots.

## Try it

1. Run `cargo build`, then open `target/debug/astynomux` (`.exe` on Windows). With **Settings → Native agent UI** on, type the bare command `omp` in a supported interactive shell. `omp --offline` is now deliberately raw in these shells. To reproduce the **explicit 1.8** path measured below, create a pane with `tsp:true` first; see [launch interception](conversation-demo.md#type-the-command).
2. Click the model chip. Type to filter the catalogue. Click a different row to **highlight** it; **Choose**, double-click, or the application's Enter key **commits** it. Which models, reasoning levels and other actions exist is up to omp. Type a draft and use Shift+Left to select text. No inference request is needed for these steps.
3. Clear the draft and enter `/quit`. Type `echo handback-ok` in the same pane. Start omp again: no reattach is required.
4. Turn native UI **off** while omp is running. The pane shows the **actual underlying grid**, not a row reconstruction. Return to the shell and type `omp` again: it now uses its normal CLI. Use Alt+P in the CLI to open the terminal picker. Turning native UI back on does not convert that plain process into a TSP producer.

## What the windows and daemon actually did

- A desktop-created shell had `tsp:true`, a null revision-0 tree, and working rows. Starting omp produced `show`, followed by sparse `patch` updates. The shell header still correctly identified the launch program as `sh`; the native decision came from the tree, not that label.
- The composer showed omp's version, tip, `10%` context meter, prompt, reasoning effort, **Smoke alpha** and submit control. Clicking the chip opened the supplied search, model rows, provider rail, reasoning choices and **Frontier** preview. Typing `beta` left only `smoke/beta` visible. A single click highlighted beta **without changing the alpha chip**. Choosing **Low** updated the picker's level. **Choose** closed the picker and changed the chip to **low · Smoke beta**. omp itself added “Session-only model: smoke/beta.” Tern also kept alpha committed on a beta click and changed its chip on Enter.
- In the same pane the draft `native update` reached cursor 13. Shift+Left produced cursor 12, anchor 13 and a visible selection. On X11 an actual non-BMP key (`🐱`) advanced the cursor by two UTF-16 units; Shift+Left selected units 0–2. The UI did not append a second copy of any of those keys.
- Running local `!echo` commands grew the transcript to 53 main children (380 nodes). The window continued to paint scrollable Bash cards, the dock stayed visible, and opening and closing `/settings` did not lose the transcript.
- In session 9, pane 10, `/quit` produced `tree_update.rows` at revision 29. The pane showed **Back to terminal rows · No active native surface**, its earlier shell output and the result of `echo handback-ok`. A new omp in the same shell produced another tree with a different ID. An **idle** native session did not time out.
- Switching the setting off immediately exposed those retained rows while the daemon still had a live tree. The next desktop-created terminal did **not** offer TSP. The same omp binary painted its colored logo, model line and keyboard-driven **Switch Model** box into the grid; `subscribe_tree` remained null at revision 0.
- The opt-in is per **pane**, not per session. In [one split session](tsp-split.png), pane 10 kept its native composer over the configured local pixel art; pane 13, launched with the setting off, kept its colored CLI after the setting was turned on again.
- The browser preview opened beside the native pane, and the existing Task surface opened and returned to it. A separate **stdio ACP** session displayed its existing **Surveyor** composer and permission dialog. Clicking **Allow once** completed the tool and displayed the written diff; the actual file contained `Field note: four trail markers recorded.` This was the existing deterministic ACP peer, not a new authenticated run of a vendor CLI.

The two “Smoke” models are local catalogue entries used to distinguish highlight from commit; no provider or model response was simulated. The composer and picker do not need inference. The harness ran with a private home and outbound IP blocked. Submitted prompts in the macOS probe produced a real “Request failed” card; no successful inference is claimed.

## Contract for the next renderer consumer

- [Protocol 1.8](../PROTOCOL.md#retained-ui-tree-stream-18), not a TSP parser in GPUI. `create`/`split.tsp` offers negotiation at PTY launch. `inspect.session.panes[].tsp` describes that offer, **not** whether a tree exists. A separate `subscribe_tree` connection supplies the visible tree; `attach` continues supplying terminal rows, scrollback and keyboard flags. ACP is a different pane mode with **no PTY**, not a second live source to overlay.
- Nodes have numeric handles and ordered children. The model chip is a clickable row with an effort child and a **separate text child** carrying the model name. Picker IDs are strings: `items` is the catalogue, `order` is the filtered sequence, `selected` is the highlight and `current` is the committed value. A picker can be live with **null focus**. The client applies whole changed nodes, removals and focus atomically; the renderer keeps viewport bookkeeping, not another document.
- Physical keys use normal addressed `input` on the PTY. A mouse control uses **one** `tree_input` for its current `(session, pane, tree_id, node)`. A rejected or ambiguous gesture is not retried as a key. No local model switch is displayed before omp reports it.
- No heartbeat. Close, suspension, invalidated surface, row paint or exit can hand back; indefinite silence alone cannot. omp chooses a backend at startup. Toggling off cannot make an already-native process paint a duplicate TUI.
- Prompt 5 did not negotiate blobs/media or expose all specialized preference and chart data. In the actual `/settings` tree the preferences node supplied a title, status-preview children and a search input, **not** the settings catalogue. The renderer shows what is there. It uses a bundled mark for the logo and draws no invented chart coordinates, metrics, or host-only composer extras. The supplied local desktop background is separate from agent media. See the [Phase 0 spec](phase0-spec.md) and [typed tree schema](../crates/core/src/surface.rs).

## Checks and limits

```sh
cargo fmt --all -- --check
cargo build
cargo test                                          # whole workspace, including Phase 1 and ACP
cargo test -p astynomux-client tree_stream           # recovery, sparse updates and addressing
cargo test -p astynomux pane::                       # gating, rendering and input semantics
cargo test -p astynomux-cli --test desktop_client   # actual create/split routing
cargo test -p astynomux-core --test tsp_host --test acp_e2e
```

On macOS `cargo build` and `cargo test` passed: **351 libtest cases, plus three standalone ACP socket cases**; ten subprocess entry points were ignored as top-level tests. The macOS GPUI window accepted physical typing and Shift+Left. Clicking its chip opened the picker; Down highlighted beta without changing alpha, then Enter changed the chip to beta. The locked macOS display did not provide a GPUI window screenshot. The Astynomux captures are from **Ubuntu 26.10 arm64, X11/Vulkan**. Both Windows x86-64 PE executables linked (`x86_64-pc-windows-gnullvm`); no Windows GUI/ConPTY runtime or Wayland session was exercised here.

The shell-side Rust client gained `watch_tree` and `tree_input`; its `create` and `split` calls now take the PTY-launch opt-in. The daemon, wire protocol, retained tree schema, pinned GPUI version and ACP implementation did not change.
