# Astynomux

Phase 1, first slice: one local child process in a PTY and the visible terminal grid. No session manager, attach protocol, scrollback, persistence, network listener, or client. The [Phase 0 draft](docs/phase0-spec.md) describes later work, not current features.

## Run and verify

From the workspace root, on stable Rust:

```sh
cargo build
cargo test
cargo run --bin astynomux-torture
cargo run --bin astynomux-torture -- --seed 42
cargo run --bin astynomux-debug -- --demo
```

`--demo` starts another executable on the slave side. It writes styled text and waits for input. The parent prints the grid, resizes the live PTY, checks the reflowed cells and cursor, then releases the child. The child queries its own terminal size and exits with 37. The demo command succeeds only if these observations match.

To inspect your own terminating command, pass its executable and arguments after `--`. No implicit shell. Example on macOS or Linux:

```sh
cargo run --bin astynomux-debug -- --size 16x3 -- sh -c 'printf "\033[1;32mhello\033[0m"; exit 7'
```

The debug command prints zero-based rows, cursor `(column,row)` and non-default style runs, then returns the child's exit code. `astynomuxd -- COMMAND [ARG ...]` runs the same core headlessly: no grid dump, no listener. Neither executable is an interactive attachment client. Child input and live snapshots are available from the library.

## Library boundary

`Pty` in `astynomux-core` allocates the host PTY with `portable-pty`. `spawn`, `write`, `resize`, `signal`, `exited` and `wait` are async. Read the current grid in a short `with_terminal` closure; subscribe to revisions **before** checking a condition to avoid missing output. `exited` reports the primary child's status; `wait` also drains output through EOF. Those are different events when a descendant still has the terminal open.

On macOS/Linux, interrupt targets the terminal's foreground group; terminate and kill target the owned child. On Windows, interrupt is console Ctrl-C input (a raw-mode reader can receive ETX), kill uses the process handle, and POSIX-style graceful termination is unsupported. Dropping `Pty` is not a promise to kill a detached process tree.

`Terminal` can also be fed incrementally without spawning a process. Its grid, not a copy of stripped stdout, holds each visible cell, colors, style flags, wide-character spacing, combining marks, cursor and DEC modes. `row_text` is a convenience view with right-hand spaces removed; use `cell` for exact data. Soft-wrapped primary lines reflow; hard line boundaries remain. The alternate screen is coordinate-addressed. Rows that leave the visible viewport are not retained. Dimensions start at 2 columns (one wide glyph) by 1 row and are capped at 1,048,576 cells per screen.

Kitty graphics APCs are opaque records: drain complete wire frames with `take_graphics`. They are not decoded, displayed, or followed as file references. The capture limit is 64 KiB per frame and 256 frames or 1 MiB queued. `take_graphics_dropped` reports losses, rather than returning truncated images.

No product code fetches anything over the network. Cargo may fetch build dependencies; after `cargo fetch --locked`, the build and tests can be run with `--offline --locked`.

## Protocol references

- [ECMA-48 control functions](https://ecma-international.org/publications-and-standards/standards/ecma-48/) and [XTerm Control Sequences](https://invisible-island.net/xterm/ctlseqs/ctlseqs.html) (DEC private modes, mouse, alternate screen, bracketed paste).
- [Kitty graphics protocol](https://sw.kovidgoyal.net/kitty/graphics-protocol/) (APC framing and chunks).
- `pty(4)`, `tty(4)` and `termios(4)` on macOS; [Linux pty(7)](https://man7.org/linux/man-pages/man7/pty.7.html) and [TIOCSWINSZ](https://man7.org/linux/man-pages/man2/TIOCSWINSZ.2const.html); [Windows pseudoconsole lifecycle](https://learn.microsoft.com/en-us/windows/console/creating-a-pseudoconsole-session).
