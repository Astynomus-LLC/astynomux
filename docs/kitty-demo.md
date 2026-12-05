# Inline images and negotiated keys

![A native macOS Astynomux window: natural-size and enlarged red pixel and the Blue Marble photograph on the left; actual bytes read by a raw PTY on the right.](kitty-inline.png)

## Run the demo

From the workspace root:

```sh
cargo build
cargo build --example kitty_probe
target/debug/astynomux
```

If a pre-1.4 daemon is already running, use a separate [config](../README.md#configuration) and data directory for the demo rather than interrupting its panes. For example, on Unix:

```sh
d=$(mktemp -d)
printf "data_dir='data'\nsocket_path='ipc/s'\n" > "$d/config.toml"
target/debug/astynomux --config "$d/config.toml"
```

Open a fresh tab and split it right. In the left pane run the **absolute** path to `target/debug/examples/kitty_probe images`; in the right pane run the same executable with `keys`. On Windows add `.exe` to both executable names. The child normally starts in the user's home, not the workspace. The Rust [probe](../crates/cli/examples/kitty_probe.rs) embeds both fixtures; no download, image viewer, special shell configuration or Kitty installation is needed.

- **Images:** the first red mark is a 1×1 PNG at column 3, row 2 (zero-based). The larger swatch places the *same* resource at column 6. The bundled [Blue Marble photograph](https://science.nasa.gov/resource/the-blue-marble/) (NASA/Apollo 17 crew, resized to 240×240) is chunked into APCs and placed at `(3,6)`, 24 columns × 12 rows. `s` scrolls three rows; Shift+Page Up/Down moves just the viewer; `c` clears the screen; `r` redraws; `q` exits. `images /absolute/path/to/image.png` uses a local PNG instead: the **probe**, not the daemon, opens the file.
- **Keyboard:** the probe requests flags 3, queries the terminal, and prints bytes read from its raw slave PTY. Press Ctrl+G, then hold and release Ctrl+Shift+G. Keep the modifiers down until after G is released to see the same modifier mask on release. `p` pops to plain mode; press Ctrl+G again. `k` re-enables Kitty; `q` exits.

## Observations

On macOS arm64 the natural red mark occupied 2×2 device pixels on a 2× display. The photo filled a 408×444 device-pixel rectangle. Scrolling moved it up three rows; scrolling the *viewer* back restored an identical photo rectangle and both red marks. Clear removed all placements and resource references from the next attachment, including marks already in history. Redrawing and closing the picture pane left only the keyboard pane, 80×24, with no images; attaching to the old pane ID returned `not_found`.

On Ubuntu arm64, a native GPUI X11 window ran under Xvfb with software Vulkan. In the [initial capture](kitty-linux.png), the natural red pixel was exactly `(255,0,0)` at window pixel `(251,117)`. The photo occupied 192×216 pixels at `(251,189)`. In the [scrolled capture](kitty-linux-scroll.png) its entire rectangle was byte-identical at `(251,135)`: exactly three 18-pixel rows up, same size. In the [cleared capture](kitty-linux-clear.png) that rectangle was solid terminal background. The sibling never acquired a placement.

The macOS probe read the following through GPUI, the addressed socket input and the actual PTY. `ESC` denotes byte `1b`, not the letters E/S/C:

| Input | Bytes read |
|---|---|
| Query after push | `ESC[?3u` |
| Ctrl+G press / release | `ESC[103;5u` / `ESC[103;5:3u` |
| Ctrl+Shift+G press / repeat / release | `ESC[103;6u` / `ESC[103;6:2u` / `ESC[103;6:3u` |
| Query after pop; plain Ctrl+G | `ESC[?0u`; one byte `07`, no release sequence |

The Linux probe also read distinct presses and matching releases for both chords, then `07` after pop. The Windows x86-64 GNU/LLVM cross-build linked the GUI, daemon, CLI and probe. No native Windows window or ConPTY run was verified; Wayland and non-US physical keyboards were not runtime-tested.

## Contract for other clients

The incoming repo had **wire 1.3**, not 1.2. Phase 1's `Terminal::take_graphics()` yielded a bounded queue of complete raw APC packets, without cursor, screen or revision. It remains available for passive capture. The daemon now handles a completed command in order with native VT actions, at its actual screen and cursor position. Replaying the queue after a PTY read would misplace images if that read also moved the cursor.

Wire **1.4** extends `attach`/`frame`, not the raw-input protocol or the checkpoint. `graphics:true` requests complete placements and newly referenced immutable RGBA resources; `keyboard_flags` defaults to zero. `DaemonClient::watch_pane` resolves resource and history deltas before publishing `Grid`, so skipped paints cannot lose an image. The GPUI painter sees no graphics escapes; the daemon sees already-encoded keyboard bytes. Independent viewers can have different font metrics, so geometry uses 8×16 virtual pixels per daemon cell, projected onto the viewer's actual text grid. See [the wire contract](../PROTOCOL.md#pane-images-and-keyboard-flags-14).

**Scope:** direct static PNG, RGB and RGBA transfers, including chunking and zlib; placement, crop, scale, stack order, query and deletion. File, temporary-file and shared-memory transport, animations and Unicode-placeholder placement are not implemented. Images survive viewer disconnect, not daemon restart. The pinned GPUI 0.2.2 exposes logical keystrokes and aggregate modifiers, not arbitrary scan codes, reliable left/right modifier identity, Num Lock, or a base-layout mapping for every key. Its X11 backend can coalesce very fast consecutive releases in one event batch; a release not delivered by GPUI cannot be reconstructed safely. Desktop command shortcuts remain reserved.

## Tests

`cargo build` and `cargo test` cover the workspace, including Phase 1. On macOS and Ubuntu arm64: **204 passed, 0 failed, 9 ignored**. The ignored entries are executable child workloads invoked by integration tests, not nine skipped protocol checks. On Unix use `(umask 077; cargo test)` if the login umask creates group-writable test directories.

For a focused run:

```sh
cargo test -p astynomux-core kitty
cargo test -p astynomux-core --test kitty_terminal
cargo test -p astynomux-core terminal::images
cargo test -p astynomux-client pane::tests
cargo test -p astynomux
cargo test -p astynomux-cli --test desktop_client red_png_and_keyboard_flags_reattach_to_the_exact_pty
```

References: Kitty's [graphics specification](https://sw.kovidgoyal.net/kitty/graphics-protocol/), [keyboard specification](https://sw.kovidgoyal.net/kitty/keyboard-protocol/) and [graphics manager](https://github.com/kovidgoyal/kitty/blob/master/kitty/graphics.c); Herdr's [native terminal painter](https://github.com/herdrdev/herdr-app/blob/master/src/terminal.rs).
