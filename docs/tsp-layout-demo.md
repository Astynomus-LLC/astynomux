# Native TSP text layout: same frames, two renderers

Click a window to inspect its full 980 × 621 capture. **Before** is a local reproduction with the unmodified renderer, not a user-supplied screenshot. No original attachment was available. Both sides use the same macOS GPUI window size, theme, daemon and retained tree.

| Screen | Before | After |
| --- | --- | --- |
| Usage overview | [![Usage before](tsp-layout/usage-before.png)](tsp-layout/usage-before.png) | [![Usage after](tsp-layout/usage-after.png)](tsp-layout/usage-after.png) |
| Conversation and actions | [![Conversation before](tsp-layout/conversation-before.png)](tsp-layout/conversation-before.png) | [![Conversation after](tsp-layout/conversation-after.png)](tsp-layout/conversation-after.png) |
| Composer and model chip | [![Composer before](tsp-layout/composer-before.png)](tsp-layout/composer-before.png) | [![Composer after](tsp-layout/composer-after.png)](tsp-layout/composer-after.png) |

- **Usage:** Before, the elapsed time split into single characters; the provider percentage and reset text spilled through Activity. After, `Updated 4.9 s ago`, `57%`, `43% left` and `resets in 1h59m` read horizontally. Each of the four headings sits above its value and detail. omp supplied a wrapping row of four columns, **no pixel widths**, and `truncate: end` on the headings. The calendar does not gain invented chart data.
- **Conversation:** Before, the letters of `copy` and `edit` fell through the user message and assistant footer. After, the top action row shows two icons, a separator and `10:21 AM`; the reply ends with a copy icon and `30 tok this turn`. These are *icon nodes* with accessible names such as `Copy answer`, not buttons with visible text `copy`.
- **Composer:** The draft `Review the offline notebook`, insertion point, model chip `high GPT-5.2` and send control are present in both captures. Before, the private-use icon in the welcome tip showed a missing-glyph box. After, the bulb sits beside the first line, the prose wraps at a word and ends with `subagents —  cancels`; the unsupported inline icon leaves a blank, not a box or a fragment.

**Controls, not TSP:** The [raw PTY](tsp-layout/raw-after.png) shows the actual colored omp CLI and terminal cursor on a pane with no TSP offer. The [stdio ACP session](tsp-layout/acp-after.png) shows the existing interactive peer’s reply to `follow up`, its Surveyor model and composer. Neither image is a replay of a TSP frame.

## Reproduce the comparison

The three [frame recordings](tsp-layout/) came from **omp 19.4.4 `--offline`** running in a private home with outbound IP blocked. `/usage` used a **synthetic local quota record** (57% used) and one sample turn. The conversation resumed a two-message demonstration transcript; no model generated that answer. The draft was entered in the live editor. These are original omp TSP frames, not redrawn screens: the replay produced the same complete node maps, roots and focus as each live subscription (101, 49 and 36 nodes respectively).

To render one exact state with a built Astynomux checkout on macOS or Linux, run this from the repository root in Bash with `jq` and Python 3. Choose `usage`, `conversation` or `composer`. No omp install, account, usage service, model or network access is required for replay.

```bash
set -eu
umask 077
screen=usage
bin="$PWD/target/debug"; recording="$PWD/docs/tsp-layout/$screen.jsonl"
d=$(mktemp -d /tmp/ax-tsp-layout.XXXXXXXX); mkdir "$d/home"
printf "data_dir='data'\nsocket_path='sock'\n" > "$d/config.toml"
cat > "$d/replay.sh" <<'SH'
#!/bin/sh
set -eu
stty raw -echo
jq -jr '"\u001b_tsp;"+.[0]+";"+(.[1]|tojson)+"\u001b\\"' "$1"
exec cat >/dev/null   # drain PTY replies and leave the final frame on screen
SH
chmod +x "$d/replay.sh"
HOME="$d/home" "$bin/astynomux-core" --config "$d/config.toml" & daemon=$!
trap 'kill "$daemon" 2>/dev/null || :; wait "$daemon" 2>/dev/null || :' EXIT
python3 - "$d" "$screen" "$recording" <<'PY'
import json, pathlib, socket, sys, time
folder = pathlib.Path(sys.argv[1]).resolve()
with socket.socket(socket.AF_UNIX) as s:
    for _ in range(100):
        try: s.connect(str(folder / 'sock')); break
        except (FileNotFoundError, ConnectionRefusedError): time.sleep(.05)
    else: raise SystemExit('Private daemon did not start')
    request = dict(version={'major': 1, 'minor': 8}, type='create', name=sys.argv[2],
                   command=[str(folder / 'replay.sh'), sys.argv[3]], tsp=True)
    s.sendall((json.dumps(request) + '\n').encode())
    reply = json.loads(s.makefile().readline())
    if reply['type'] != 'created': raise SystemExit(reply)
PY
HOME="$d/home" "$bin/astynomux" --config "$d/config.toml"
```

Select the session in the sidebar if the window opens on the roster. The replay stays at the captured revision; it is a visual comparison, not an interactive omp session. For live controls, use the [native omp demo](tsp-native-demo.md#try-it).

## Diagnosis and verification

The daemon retained the complete strings, spans and layout hints. The desktop gave **every node a zero minimum width**, including compact controls, and treated labels as wrappable body text. An unrecognized icon name became another text element. In a constrained flex row, the text GPUI drew could extend several lines beyond the space reserved for its control.

The shared native layout now keeps GPUI’s intrinsic text measurements for inline content. Controls can move as units; a soft-wrapping prose node or editor can still take the space left by its siblings. A wrapping row shares surplus width among its columns. When a producer actually specifies a `ch` extent, the renderer uses the shaped advance of `0` at the node’s font and size, not a fraction of a fixed body size. No new daemon-side measurement, wire fields, font dependency or GPUI version change.

```sh
cargo test -p astynomux pane::native::   # Painted text positions, wrapping, ch extents and icon slots
cargo build && cargo test               # Workspace, including Phase 1, TSP and ACP
```

The macOS workspace build and tests passed. On Ubuntu 26.10 arm64, the desktop and daemon built, all 12 native-view tests passed, and the [X11 window](tsp-layout/usage-linux.png) displayed the same four headings and the complete reset line. The minimal VM needed a GPUI fallback font installed (DejaVu Sans). The Windows x86-64 desktop and daemon cross-linked; Windows window behavior and Wayland were not exercised.
