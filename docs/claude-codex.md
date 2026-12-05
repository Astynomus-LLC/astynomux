# Claude Code and Codex pane status

Select the adapter **when creating the pane**. The harness or its wrapper inherits `ASTYNOMUX_ADAPTER`, `ASTYNOMUX_RUN` and `ASTYNOMUX_SOCKET`. Run `astynomux-cli hook`, `ingest`, or `follow` **inside that launch environment**, not in an unrelated terminal. Do not copy the environment into a settings file, share it across panes or reuse it after a respawn. `astynomux-cli watch` is the consumer: it receives normalized states, not native payloads. Attach to the pane to answer; an observation does not grant or deny a permission.

The status bridge is local. It does not configure the harness's inference provider, install a global hook, read global histories, or authorize the provider's network use. Use a loopback provider for offline inference, and enforce an outbound firewall policy on the harness if off-host traffic must be impossible. A local adapter does **not** make a default commercial harness offline.

## Interactive hooks

These examples use a POSIX shell and `jq` for **setup only**. Put `astynomux-cli`, `claude` and/or `codex` on PATH. `M` must be an absolute path visible to the child. Generate a private settings file instead of changing your usual configuration:

```sh
umask 077
D=$(mktemp -d)
M=$(command -v astynomux-cli)
# @sh safely quotes the executable even if it contains spaces or apostrophes.
hook_config() {
  jq -n --arg exe "$M" --args '
    {hooks: ($ARGS.positional | map({key: ., value: [{hooks: [
      {type: "command", command: ([$exe,"hook"] | @sh)}
    ]}]}) | from_entries)}' "$@"
}

# For these offline examples only: isolate HOME, workspace and provider env.
# Keep the pane's generation credentials, never an inherited provider token.
mkdir "$D/home" "$D/work"
cat > "$D/local-env" <<'SH'
#!/bin/sh
dir=$(dirname "$0")
cd "$dir/work" || exit 1
exec env -i PATH="$PATH" HOME="$dir/home" TERM="${TERM:-xterm-256color}" \
  ASTYNOMUX_ADAPTER="$ASTYNOMUX_ADAPTER" ASTYNOMUX_RUN="$ASTYNOMUX_RUN" \
  ASTYNOMUX_SOCKET="$ASTYNOMUX_SOCKET" \
  HTTP_PROXY=http://127.0.0.1:1 HTTPS_PROXY=http://127.0.0.1:1 \
  ALL_PROXY=http://127.0.0.1:1 NO_PROXY=127.0.0.1,localhost "$@"
SH
```

**Claude Code 2.1.325.** `--settings` adds these synchronous command hooks to this invocation. Do not use `--bare` or `--safe-mode`: they disable hooks. For example, with an already-running Anthropic Messages-compatible server at `127.0.0.1:8080` (replace `local-model` with its actual model identifier):

```sh
hook_config UserPromptSubmit PreToolUse PostToolUse PostToolUseFailure \
  PermissionRequest Elicitation ElicitationResult Notification Stop StopFailure \
  > "$D/claude-settings.json"
mkdir "$D/claude-home"
"$M" create claude-work --adapter claude -- sh "$D/local-env" \
  CLAUDE_CONFIG_DIR="$D/claude-home" CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1 \
  ANTHROPIC_BASE_URL=http://127.0.0.1:8080 ANTHROPIC_API_KEY=local-only \
  claude --model local-model --setting-sources '' --strict-mcp-config \
  --settings "$D/claude-settings.json" --permission-mode manual
```

A tool approval gives `working` → `waiting_for_input`. After you approve it, the tool result gives `working`; the foreground `Stop` gives `done`. `Stop` is the end of a **response**, not proof the process exited or all work succeeded. Other configured hooks can extend a turn. SDK/print mode can also request a decision; if no SDK host can answer, Claude may immediately deny the call rather than leave a visible prompt.

**Codex 0.172.0.** Configure the hooks in a private `$CODEX_HOME/hooks.json`. `--no-daemon` keeps this local CLI and its hook subprocesses in the selected pane's launch environment. Codex requires review of the hook definitions: open `/hooks` in its TUI and trust the generated local command before submitting a task. Changing its definition requires review again. Do not bypass trust for a project you have not reviewed. For an already-running local Responses API provider:

```sh
mkdir "$D/codex-home"
hook_config UserPromptSubmit PreModelRequest PreToolUse PermissionRequest \
  PostToolUse Stop Interrupt > "$D/codex-home/hooks.json"
cat > "$D/codex-home/config.toml" <<'TOML'
model_provider = "localdemo"
model = "local-model"
check_for_update_on_startup = false
[model_providers.localdemo]
name = "Local inference"
base_url = "http://127.0.0.1:8080/v1"
wire_api = "responses"
supports_websockets = false
[analytics]
enabled = false
[feedback]
enabled = false
TOML
"$M" create codex-work --adapter codex -- sh "$D/local-env" CODEX_HOME="$D/codex-home" \
  codex --no-daemon --sandbox read-only --ask-for-approval on-request
```

`PermissionRequest` means Codex requests a decision; with a guardian or other policy hook the decision may not come from a human. Under interactive manual review, answering the prompt lets Codex continue with a tool or the next model request. Sending no output from `astynomux-cli hook` leaves the decision to the harness. No changes to the user's ordinary harness settings are necessary. On Windows use the same `hooks` JSON with a `command`/`args` pair for Claude or a `commandWindows` override for Codex that invokes the absolute CLI executable with `hook`. Shell quoting in the examples above is POSIX-specific.

## Codex event streams and exact-file following

**`codex exec --json`** writes native NDJSON to stdout. Pipe only stdout (not stderr) into `ingest`, which reads complete LF-terminated records and does not print them to the PTY. This Bash example preserves failures and uses the local Codex provider configured above. It disables hooks to avoid reporting the same turn through two independently scheduled inputs:

```sh
"$M" create codex-batch --adapter codex -- sh "$D/local-env" CODEX_HOME="$D/codex-home" \
  bash -o pipefail -c 'codex --disable hooks exec --json --ephemeral --skip-git-repo-check "$2" | "$1" ingest' \
  bash "$M" 'Summarize the current directory without changing anything.'
```

**Native rollouts** use a different envelope: `{"type":"event_msg","payload":{"type":"task_started",...}}`. To track a foreground interactive thread's **existing, exact** rollout file, register `astynomux-cli follow /absolute/path/to/that-rollout.jsonl` from its pane generation. Use the path supplied by that foreground thread (for example its command-hook `transcript_path` **when it exists**). Do not tail a global directory, choose the newest file, or feed a child's rollout. The follower starts at EOF; it is not a replay and cannot recover a turn start that was already written. A new thread's path can be known before the file exists. Do not create or truncate a file owned by Codex.

For an event-log producer you control, create a **new, private, empty file per launch**, register it, then append native records to it. For example, the body of a pane wrapper can use:

```sh
umask 077
log=$(mktemp) || exit 1
trap 'rm -f "$log"' 0
astynomux-cli follow "$log" || exit 1
codex --disable hooks exec --json --ephemeral --skip-git-repo-check 'Say hello.' >> "$log"
rc=$?
printf 'Press Enter after the watcher receives the final state.\n'
IFS= read -r unused
exit "$rc"
```

A durable rollout shows turn boundaries but **does not persist approval requests** in 0.172.0. A raw function call, an escalated argument, a nonzero tool exit, or a question mark in assistant text is not proof the user is being asked. The interactive hooks above or **live app-server status notifications** supply that distinction. An app-server host can keep its normal bidirectional stdio session and append the following native notification lines, unchanged, to the per-launch file:

1. Save the **foreground** `thread.id` returned by `thread/start`/`thread/resume`.
2. Copy only lines whose method is `thread/status/changed` or `turn/completed` **and** whose `params.threadId` equals that ID. Write each original line plus its original LF promptly. Never pass all threads from a shared server to the adapter.
3. Continue to display/respond to server requests through the existing client. Do not redirect all of app-server stdout to a one-way pipe: it includes requests that require replies.

`status.type = "active"` with `activeFlags: ["waitingOnApproval"]` or `["waitingOnUserInput"]` is an explicit wait, including while the approval UI is open; the subsequent empty active flags are positive evidence of resumed work. `idle` alone is **not** completion. Native files and harness transcripts may contain sensitive content; use a private directory, keep them only as long as needed, and do not distribute them as status events.

## What becomes a state

| Source | Signals | Normalized result |
|---|---|---|
| Claude command hook | `UserPromptSubmit`, `PreToolUse`, `PostToolUse`, `ElicitationResult`, non-interrupt `PostToolUseFailure` | `working` (an individual tool error can return control to Claude) |
| Claude command hook | `PermissionRequest`, `Elicitation`, or `Notification.notification_type` = `permission_prompt`, `elicitation_dialog`, `elicitation_url_dialog` | `waiting_for_input` |
| Claude command hook | `Stop`; `StopFailure.error` = `rate_limit`, `account_on_hold` or `billing_error`; another `StopFailure` category | `done`; `blocked`; `error`, respectively |
| Codex command hook | `UserPromptSubmit`, `PreModelRequest`, `PreToolUse`, `PostToolUse`; `PermissionRequest`; `Stop`; `Interrupt` | `working`; `waiting_for_input`; `done`; `blocked` (interrupted), respectively |
| Codex exec | `turn.started`, `turn.completed`, `turn.failed` | `working`, `done`, `error` |
| Codex rollout `event_msg.payload.type` | `task_started` / `turn_started`; `task_complete` / `turn_complete`; completion or abort carrying an `error` object | `working`; `done`; `error` (takes precedence) |
| Codex rollout | `turn_aborted` with reason `interrupted` or `budget_limited` | `blocked` unless the abort has an error |
| Codex foreground app-server notification log | Active with no flags; explicit wait flags; `systemError`; `turn/completed` with status `completed`, `failed` or `interrupted` | `working`; `waiting_for_input`; `error`; `done`, `error` or `blocked` |

No normalization of dialogue, tool arguments, error messages or subagent results. Details are fixed descriptions. Foreground hooks with `agent_id` identifying a child, background-agent notifications, `SubagentStop`, token counts and ordinary completed items are ignored. Codex rollout records whose `root_turn_id` identifies a different turn are ignored. An API retry (`PostModelRequest` failure or exec's top-level `error`) is not necessarily a failed turn. Claude's late `idle_prompt` after `Stop` is not a demand for attention. Missing or unfamiliar signals do not imply success, a pending approval or activity.

**Primary references:** [Claude Code command hooks and event schemas](https://code.claude.com/docs/en/hooks), [Codex hooks and trust](https://developers.openai.com/codex/hooks/), [Codex exec JSON mode](https://developers.openai.com/codex/noninteractive/), [0.172.0 exec event types](https://github.com/openai/codex/blob/rust-v0.172.0/codex-rs/exec/src/exec_events.rs), [rollout wire names and terminal errors](https://github.com/openai/codex/blob/rust-v0.172.0/codex-rs/protocol/src/protocol.rs), [what Codex actually persists](https://github.com/openai/codex/blob/rust-v0.172.0/codex-rs/rollout/src/policy.rs), [live thread status schema](https://github.com/openai/codex/blob/rust-v0.172.0/codex-rs/app-server-protocol/schema/json/v2/ThreadStatusChangedNotification.json).
