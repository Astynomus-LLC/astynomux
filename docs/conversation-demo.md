# Native ACP conversations

[Watch the native controls demo](conversation-input.gif) · [Observed results and platform limits](#what-the-window-and-the-agent-did)

## Type the command

Open a terminal tab with **Settings → Native agent UI** on. Only `omp` opens natively by default; Codex, Claude, Gemini and OpenCode keep their own terminal UIs. Install the harness on the shell's PATH; Astynomux doesn't fetch a CLI or sign in. To repeat the opt-in Codex demo in Bash or zsh, put `intercept_harnesses = ["omp", "codex"]` at the top level of the daemon TOML and restart the daemon first. To use the native renderer without changing command interception, [create an explicit ACP session](#claude-code-codex-and-gemini-cli).

1. `cd` into a work directory. Run `note=kept; printf '%s %s\n' "$$" "$PWD"`.
2. Type `codex`. The pane header changes to **codex**, its current directory and **Return to shell**. `/quit` or `/exit` in the ACP composer ends just this launch. Run `printf '%s %s %s\n' "$$" "$PWD" "$note"` in the returned terminal.
3. Run `codex --version`. Then run `printf '#!/bin/sh\ncodex\n' > run-codex.sh; sh ./run-codex.sh`. The first prints the vendor version. The second starts **Codex's own TUI**, even though all three streams are still terminals. End it using the CLI's controls.
4. Turn native UI off and type the bare name again in the **same tab**. No new shell, split, or daemon restart is required.

**Observed:** On Ubuntu/X11, **New Tab** created session 1, pane 2 with the default login Bash. Typing `codex` opened the [native composer](launch-codex.png). After `/quit`, [the terminal](launch-handback.png) printed the same PID `39114`, `/tmp/ax-display/work`, and the unexported value `kept`. `codex --version` printed `codex-cli 0.174.0`; a script calling that command exited 0. A different script running bare `codex` showed the [real sign-in chooser](launch-script.png) with no foreground in `inspect`. Clicking **Return to shell** released a second native launch. Clicking **Turn off** in Settings wrote `native_ui:false`; the next bare `codex` in that same tab opened the CLI, not the composer.

With all five routes enabled, typing [claude](launch-claude.png), [gemini](launch-gemini.png), and [opencode](launch-opencode.png) in a second desktop-created Bash pane opened their native ACP composers. Typing [omp](launch-omp.png) opened the TSP composer and model chip, not the ACP composer. Typing `/quit` in each returned to PID `94246`, `/tmp/ax-display/work`, with `note=kept`. For omp this was the CLI's own slash command.

On macOS arm64, one zsh pane launched the real **Codex 0.174.0**, **Claude Code 2.1.337**, **Gemini CLI 0.72.0** and **OpenCode 1.19.6**. All four returned live ACP controls in state `ready`. Bare **omp 19.4.4** published a 31-node tree; its editor received `/quit`, and submitting that command ended the producer. After every launch the original PID, directory (including a space), pane and local variable survived. With the setting off, bare Codex painted its actual sign-in screen. Outbound Internet was blocked; no hosted or local model turn is claimed for these vendor launch checks.

### Boundary and platform limits

* The Rust daemon installs command-entry hooks for the **primary interactive shell**, not a PATH shim. A script can `exec` a harness with the same parent and all three PTY descriptors as a typed command. Process ancestry and `isatty` alone cannot distinguish those cases; parsing terminal output is already too late. The shell identifies a complete bare command and resolves its executable. The helper checks the descriptors (and foreground process group on Unix) before requesting a lease. Unknown commands, explicit paths, aliases/functions, arguments, scripts, redirects, pipelines and compound commands are left to the shell. No user profile is rewritten.
* Unix integration uses [zsh `preexec`](https://zsh.sourceforge.io/Doc/Release/Functions.html#Hook-Functions), [fish `fish_preexec`](https://fishshell.com/docs/current/language.html#event-handlers), or Bash's prompt/DEBUG hook with [Readline](https://www.gnu.org/software/bash/manual/html_node/Bash-Builtins.html#index-bind) evidence. Apple Bash 3.2 needs a fresh whole history entry. Without trustworthy input evidence (e.g. suppressed history on 3.2, an existing Bash debugger, or a profile that discards the prompt hook), the command stays raw. Unsupported shell primaries, including `sh`/dash and PowerShell, do not intercept. On Linux, real Fish 4.9.3 launched native Codex; a script under Fish and a bare command in dash both ran the raw CLI. Windows uses interactive [`cmd.exe` console aliases](https://learn.microsoft.com/en-us/windows/console/console-aliases) and unexpanded console history, not a shim in batch scripts. The Windows x86-64 daemon linked; **no Windows/ConPTY runtime was exercised**.
* Claude uses the existing stream-json adapter; Codex uses its app-server adapter. Gemini runs `gemini --acp`. [OpenCode's native command](https://opencode.ai/docs/acp/) is `opencode acp`: the actual process answered stdio `initialize` with ACP 1, returned a `sessionId` plus model/mode choices from `session/new`, then sent `session/update`. This version needed access to its **own loopback service** for `session/new`; allowing only loopback worked. No OpenCode adapter or new Astynomux network endpoint.
* [Protocol 1.9](../PROTOCOL.md#shell-foregrounds-19) adds a transient foreground to a terminal leaf, not a new primary, session ID or respawn recipe. Only successful ACP startup exposes a conversation. TSP negotiation is fixed when its PTY is created, so an intercepted omp gets its own short-lived PTY at the same leaf size; the waiting shell keeps its original grid. Explicit ACP sessions and explicit `tsp:true` launches retain their previous behavior. No normalized conversation, ACP transport, retained-tree or GPUI dependency change.

### Run the checks

```sh
cargo build
cargo test
cargo test -p astynomux-core --test acp_e2e interactive_shell_launch_interception
```

The focused Unix test needs Bash, not installed vendors. It uses two real PTYs, one daemon and independent executable peers. It checks both adapters' allow/deny results on disk, native ACP turns, TSP input and exit, generation-safe close, the shell's own unexported state, and **actual** argv, stdin, stdout, stderr and exit codes for raw executions. Those peers test the control path, not vendor inference.

`cargo fmt --all -- --check`, `cargo build` and `cargo test` passed on macOS arm64. The workspace run passed 413 libtest cases and all four standalone ACP/launch socket cases, including Phase 1; ten entries are subprocess fixtures. Ubuntu arm64 also passed the build and suite with `(umask 077; PS1='' cargo test)`. With Ubuntu's stock dash prompt, the existing Phase 1 startup test timed out comparing `DEFAULT-SHELL-RAN` against the observed row `$ DEFAULT-SHELL-RAN`; using an empty prompt lets the unmodified output assertion test the command instead of its timing. Windows `x86_64-pc-windows-gnullvm` cross-linked the daemon, desktop and CLI, not a runtime test. The pinned dependency graph still emits Cargo future-compatibility notices.

## Claude Code, Codex and Gemini CLI

Install the CLI you want to use; Astynomux does not download it, sign in, or choose a model provider. Start the daemon with that CLI's local provider configuration and environment. From the workspace root, with `cfg` pointing at the same daemon config as the desktop:

```sh
bin="$PWD/target/debug"
root=$(mktemp -d); root=$(cd "$root" && pwd -P)
for name in claude codex gemini; do mkdir "$root/$name"; printf 'count=0\n' > "$root/$name/receipt.txt"; done
"$bin/astynomux-cli" --config "$cfg" create-acp Claude --cwd "$root/claude" --adapter claude
"$bin/astynomux-cli" --config "$cfg" create-acp Codex --cwd "$root/codex" --adapter codex
"$bin/astynomux-cli" --config "$cfg" create-acp Gemini --cwd "$root/gemini" -- gemini --acp
"$bin/astynomux" --config "$cfg"
```

Select a session, send an edit request, review the arguments, then allow or deny the individual tool. A CLI's own permission policy determines when it asks; do not enable auto-approval to test the dialog. `-- PROGRAM ARG ...` can select the executable, provider or other native flags for a translated session too. Omit the transport flags for Claude and Codex; the adapter supplies them.

| CLI boundary | What reaches the existing ACP host |
|---|---|
| [Claude Code stream-json](https://code.claude.com/docs/en/cli-reference) and its [SDK permission callback](https://platform.claude.com/docs/en/agent-sdk/permissions) | Assistant blocks and deltas, tool use and results, full `Write` images or `Edit` hunks against `originalFile`. A `can_use_tool` control request waits for the selected allow/deny response with the original input. |
| [Codex app-server](https://developers.openai.com/codex/app-server) | One thread, correlated turns, streamed message and item events, `fileChange` records and server-initiated approval RPCs. Exact offered decisions round-trip. An ambiguous patch stays in tool arguments instead of becoming invented file contents. `codex exec --json` is not the interactive transport. |
| [Gemini CLI native ACP](https://github.com/google-gemini/gemini-cli/blob/v0.72.0/docs/cli/acp-mode.md) | Direct `initialize`, `session/new`, `session/prompt`, `session/update`, file and permission requests. No translator. |

All three use the existing `subscribe_conversation` and `answer_permission` paths. Phase 1's PTY hooks/log followers publish **state**, not a correlated bidirectional conversation. An edit reported by an adapted CLI is `written:false` even if it changed the file; only a write performed by the ACP host can set `written:true`.

### Observed in the desktop

These are captures of the running macOS GPUI window. Each run started with a separate eight-byte `receipt.txt` containing `count=0\n`. A local socket client sent the prompts; each **allow** was a click in the ordinary permission dialog. A separate subscriber recorded the selected option, tool state and diff; the resulting bytes were checked on disk.

- **Claude Code 2.1.325:** [Permission](acp-claude-permission.png) · [Transcript](acp-claude-result.png). `Read` returned the original count. **Allow once** answered `can_use_tool` for `Edit`; its structured patch replaced `count=0` with `count=9`, preserving the newline. The model also tried the edit a second time: that tool correctly failed because `count=0` no longer existed. The final read returned `count=9`. The pane showed both outcomes and the agent's reply, not two successful edits.
- **Codex 0.173.0:** [Permission](acp-codex-permission.png) · [Transcript](acp-codex-result.png). The model requested `apply_patch` through `exec_command`; Codex recognized the patch and emitted a `fileChange` item with a numbered hunk. The preview appeared while the old bytes were still on disk. **Allow once** returned the native `accept` decision. The tool completed, the reply said the patch was applied, and the file contained `count=9\n`.
- **Gemini CLI 0.72.0:** [Permission](acp-gemini-permission.png) · [Transcript](acp-gemini-result.png). The real `gemini --acp` process advertised protocol **1** and `agentInfo.version:"0.72.0"`; `session/new` returned a session ID. `write_file` proposed `count=9` without a trailing newline. Clicking **Allow** returned **`proceed_once`**, not **`proceed_always`**. The same diff changed from *Proposed* to *Written by host*. The tool completed, the agent replied, and the file contained exactly seven bytes.

**Negative control:** Separate live requests tried to change the count to `1`. A socket client used the same `answer_permission` operation as the dialog. Claude issued two edit requests; selecting `deny` on each left the file unchanged. Gemini's `cancel` rejected the tool and returned the turn to ready. On a fresh Codex thread, `cancel` declined the patch **and interrupted the turn**. All three receipts retained their exact post-approval bytes. In an earlier Codex turn the model repeated its success message without issuing a tool call; that was not counted as an edit or a permission test.

**Model setup for these captures:** This tested the three **real CLIs**, not their vendors' hosted models. All three used the same local Qwen2.5-3B-Instruct Q4_K_M through llama.cpp b12931. The daemon and its children had isolated CLI homes, no provider accounts, and outbound connections restricted to the two local inference ports.

- Claude used `ANTHROPIC_BASE_URL` pointed at llama.cpp, a local API key, `--bare --model local-qwen --permission-mode manual --tools Read,Edit`. The tested model configuration advertised `Read` and `Edit`, not `Write`. Asking the model to say it had written a file was **not** counted as a write.
- Codex used a local provider with `wire_api="responses"`, `requires_openai_auth=false`, `supports_websockets=false`, `sandbox_mode="read-only"`, `approval_policy="on-request"` and `approvals_reviewer="user"`. `gpt-5.5` was a llama.cpp **alias for that same local Qwen**, used to select Codex's tool dialect.
- Gemini used `--acp --model local-qwen`, `GOOGLE_GEMINI_BASE_URL` pointed at a loopback LiteLLM 1.112.1 Google-format endpoint, and a local key. In a separate run `write_file` on a **nonexistent** file failed during Gemini's read-before-write (`Error checking existing file: No such file or directory`). Editing the existing receipt worked; the daemon does not disguise a missing file as an empty one.

**Regression checks:** `cargo test -p astynomux-core --lib acp::adapters` exercises native IDs, streaming/replayed text, edits, approval scope, withdrawal and cancellation. `cargo test -p astynomux-core --test acp_e2e` runs three real process/socket cases, including native-format peers for deny/allow, exact disk contents, stale request keys and restart/respawn. Those peers require no installed harness or model and are **not** the demonstration above.

`cargo fmt --all -- --check`, `cargo build`, and `(umask 077; cargo test)` passed on macOS arm64: 316 libtest cases plus all three standalone ACP socket cases, including the Phase 1 suites. Nine ignored entries are subprocess helpers. The pinned `block` and `proc-macro-error2` dependencies still emit Cargo future-compatibility notices. The same three daemon socket cases passed on Linux arm64. The Windows x86-64 daemon and ACP test executable linked; no Windows runtime or Linux GUI/real-CLI run is claimed for these adapters.

## Try permissions, input, interrupt and model selection

No model, credentials or network service required. The Rust peer below is an independent ACP executable. It reads stdin, makes real file requests and waits for JSON-RPC answers; it does not draw the window. From the workspace root in Bash on macOS or Linux:

```bash
umask 077
cargo build
bin="$PWD/target/debug"
peer=$(cargo test -p astynomux-core --test acp_e2e --no-run --message-format=json |
  jq -r 'select(.target.name? == "acp_e2e" and .executable != null) | .executable')
d=$(mktemp -d /tmp/ax-input.XXXXXXXX); d=$(cd "$d" && pwd -P)
mkdir "$d/notes"
printf "data_dir='data'\nsocket_path='socket'\n" > "$d/config.toml"
"$bin/astynomux-core" --config "$d/config.toml" & daemon=$!
for i in {1..100}; do [ -S "$d/socket" ] && break; sleep 0.05; done
create() {
  jq -nc --arg n "$1" --arg cwd "$d/notes" --arg p "$peer" --argjson extra "$2" \
    '{version:{major:1,minor:6},type:"create_acp",name:$n,cwd:$cwd,
      command:([$p,"--interactive-acp"]+$extra)}' | nc -w 10 -U "$d/socket"
}
create notebook '[]'
create fixed '["--fixed-model"]'
"$bin/astynomux" --config "$d/config.toml"
kill "$daemon"
```

Select **notebook**. Type each phrase into the composer, not a shell:

1. Send `stream` and watch the user row, then the partial and complete agent reply.
2. Send `write note`. Deny it and check that `$d/notes/field-note.txt` does not exist. Send `write note` again and allow it; inspect the file.
3. Send `long turn`, click **Stop**, then send `follow up` without reopening the session.
4. Open the model chip, choose **Atlas**, and send `follow up` again. Select **fixed** to compare a harness that reports a model but offers no alternative.

For two independent requests, send `write two notes`. Decide the field note and choose **Allow draft notes for this session** for the draft. Send the same prompt again: the agent still asks about the field note but remembers its draft decision. **Stop** in a permission dialog interrupts the run rather than selecting an option.

For automated socket/stdio assertions run `cargo test -p astynomux-core --test acp_e2e`. The full workspace command is `cargo test` (on Unix, use a private umask for temporary daemon directories). [Wire contract for other clients](../PROTOCOL.md#interactive-conversation-controls-16).

## What the window and the agent did

The [recording](conversation-input.gif) uses frames from the running macOS GPUI window. Messages came from typing in the composer; decisions came from individual clicks. A separate read-only socket subscriber recorded their order.

- **Send and stream:** Clicking **Send** showed `stream` as the only message. The Rust peer's first text, `Opening the field journal.`, arrived 1.60 seconds later. Two more chunks extended that same agent row; `The route is clear.` arrived at 4.81 seconds. Enter also sent a message.
- **Real permission:** `omp` 19.4.3 used a local Qwen2.5-3B-Instruct through llama.cpp on loopback. **Allow once** cleared the request while the agent was still running. `/bin/cp receipt.txt approved-copy.txt` completed; the destination held the same eight bytes (`count=9` and a newline). On a second copy, **Always reject** produced `Tool call rejected by user (bash)`, a **Failed** tool card and no `denied-copy.txt`. The model nevertheless *said* it had copied the file. Its prose is not the tool result.
- **Scope and cancellation:** With the Rust peer, the draft choice sent `draft:yes/session` unchanged. On the next turn the agent wrote the draft without asking again and still asked about the other file. Clicking **Stop** in an unanswered dialog recorded `cancelled`, not a denial.
- **Interrupt and resume:** Clicking **Stop** during actual omp text generation left 106 characters of its partial reply. The daemon published `running → cancelling → interrupted`. In the same pane the next prompt received `shoreline`. No process restart or new session.
- **Models:** The two-model peer switched from **Surveyor** to **Atlas**; the next reply identified `atlas/v2`. The fixed peer showed **Surveyor · Read only**, and clicking it opened nothing. The real omp session advertised only its local Qwen model; it was not used as evidence of a multi-model switch.

The Tern reference run of the omp CLI offered **Approve bash for this session**. The same omp version over ACP instead offered **Allow once**, **Always allow**, **Reject**, and **Always reject**. Those are different interfaces, not labels to translate. A session scope exists in Astynomux only when the harness offers and honors it.

On [Ubuntu 26.10 arm64, X11](conversation-input-linux.png), the native window accepted typing, one click allowed the real file write, **Stop** showed **Interrupted**, and the subsequent prompt received a reply. Both ACP socket tests also passed there. Windows x86-64 desktop and daemon linked as GUI/console PE executables; no Windows window or Wayland session was exercised.

On macOS, `cargo fmt --all -- --check`, `cargo build` and `cargo test` passed: 300 libtest cases plus the two standalone ACP socket cases, including the Phase 1 suites. Nine ignored entries are subprocess helpers. Cargo reported future-compatibility notices for the pinned transitive `block` and `proc-macro-error2` crates.

## Earlier rendering comparison

![Astynomux and Tern rendering the same request in separate real omp sessions](conversation-comparison.png)

[Full-resolution Astynomux window](conversation-native.png) · [Comparison with the two supplied design references](conversation-references.jpg). The supplied images show compact dashboard navigation and Capy’s composer, not an omp transcript. The Tern reference above is a separate live run captured with Tern 0.9.40’s renderer. Both windows were 1160 × 880 points. The [Phase 0 spec](phase0-spec.md) describes universal ACP rendering in §§3–4; it has no separately titled “Conversation design” section.

### What the Prompt 2 window showed

- **Live write, macOS arm64:** Real `omp` 19.4.1 ran against llama.cpp b12931 and Qwen2.5-3B-Instruct Q4_K_M on loopback. A separate local socket client sent the turn. The window showed the user’s request, `write` with its arguments, **Completed**, the returned byte count, and the agent’s answer. The inline diff showed `− count=0`, `+ count=9` and **No final newline**. The workspace file contained the seven bytes `count=9`, matching the daemon’s `written: true` postimage. Tern ran the same request against a separate file and the same local model. Neither session used a provider account.
- **[Permission](conversation-permission.png):** Before interactive controls were added, a second turn requested `/bin/cp receipt.txt approved-copy.txt`. The pane-local GPUI dialog showed the command, arguments and four choices. At that phase, clicking a choice, closing the dialog and reopening it left revision 23 unchanged and the destination nonexistent. This capture records the display-only baseline, not the current behavior.
- **[Native UI off, real terminal](conversation-terminal.png):** Switching Settings to **Turn off** persisted `native_ui: false`. A separately launched interactive `omp` in a PTY displayed its own logo, write output, CLI model line and cursor in terminal cells. Turning the setting back on did not replace that PTY. The original [stdio-only pane with native UI off](conversation-stdio-off.png) showed an explanation, not invented terminal output. A [restored, stopped ACP pane](conversation-stopped.png) showed **Harness stopped**, with no live transcript. **New terminal tab** opened a shell and left the stopped session intact.
- **Workspace and appearance:** Opening the browser split kept the transcript and composer on its left. **Changes** opened the existing task surface; this plain directory correctly reported no managed worktree. With an explicit local `background_image`, [the same conversation rendered over pixel art](conversation-art.png). There is no default illustration.
- **[Linux arm64 / X11](conversation-linux.png):** Ubuntu 26.10, Xvfb. The GUI opened and rendered a different executable, the existing Rust ACP integration peer. Its `Count: four.` message, completed `Record inventory` card and `+1 −2` ledger diff used the same component as omp. **Windows x86-64:** desktop and daemon linked as PE executables; no Windows window was run. Wayland was not exercised.

### Protocol 1.5 baseline

1. [`inspect.panes[].mode`](../PROTOCOL.md#conversation-stream) is `acp` only after `create_acp` has completed its handshake. Omitted mode means terminal. A running, screen-classified PTY has no conversation stream. Conversely, a stdio primary rejects `attach`: there is no same-process terminal to reveal when native UI is disabled. The shell does not restart, duplicate or impersonate it.
2. Protocol 1.5 supplied no current model or choices. The 1.6 controls opt-in reports harness configuration; neither version infers a model from launch arguments.
3. `subscribe_conversation` supplies an addressed snapshot and revisioned `put` / `append_text`. A permission references its tool item for the operation, and `prompt` is a separate control transaction. In 1.6 a decision is another `put` at the same item ID. The 1.5 renderer did not have the new input controls.

### Repeat the original rendering-only workload

From the workspace root, on macOS or Linux with Bash, `jq` and Unix-socket-capable `nc`. This uses the same independent peer as the Linux capture, not prerecorded GUI data. Run the blocks in one shell.

```bash
umask 077
cargo build
bin="$PWD/target/debug"
peer=$(cargo test -p astynomux-core --test acp_e2e --no-run --message-format=json |
  jq -r 'select(.target.name? == "acp_e2e" and .executable != null) | .executable')
d=$(mktemp -d /tmp/ax-conv.XXXXXXXX); d=$(cd "$d" && pwd -P)
mkdir "$d/ledger"; printf 'item=count\ncrates=4' > "$d/ledger/ledger.txt"
printf "data_dir='data'\nsocket_path='socket'\n" > "$d/config.toml"
"$bin/astynomux-core" --config "$d/config.toml" & daemon=$!
for i in {1..100}; do [ -S "$d/socket" ] && break; sleep 0.05; done
call() { jq -c '. + {version:{major:1,minor:5}}' | nc -w 10 -U "$d/socket"; }
s=$(jq -nc --arg peer "$peer" --arg cwd "$d/ledger" \
  '{type:"create_acp",name:"fixture-ledger",cwd:$cwd,command:[$peer,"--acp-fixture"]}' |
  call | jq -er '.session.id')
"$bin/astynomux" --config "$d/config.toml" & desktop=$!
prompt() { jq -nc --argjson s "$s" --arg text "$1" '{type:"prompt",session:$s,text:$text}' | call; }
prompt 'Count and record the inventory'
```

Select **fixture-ledger**. Once `Record inventory` completes, request the dialog. This older peer deliberately expects no answer; use **notebook** above to exercise interactive controls.

```bash
prompt 'Request the next operation'
```

For the CLI comparison, turn native UI off in Settings, open **New terminal tab**, and run your local `omp --offline` there. Quit the demo window when finished; `kill "$daemon"` stops the isolated daemon. For the real-model socket workload, see the existing [omp/llama.cpp example](../crates/core/examples/omp_acp.rs); unlike this interactive recipe, it terminates its session after collecting evidence.

## Checks

```sh
cargo fmt --all -- --check
cargo build
(umask 077; cargo test)                      # includes Phase 1 suites and the ACP socket test
cargo test -p astynomux-client conversation_stream
cargo test -p astynomux                      # shell presentation, diffs, gate and settings
```

The Prompt 2 baseline on macOS was 288 libtest cases plus the standalone ACP socket test; nine ignored entries are child-program entry points. Its Cargo future-compatibility notices were from pinned transitive dependencies (`block`, `proc-macro-error2`), not project warnings.
