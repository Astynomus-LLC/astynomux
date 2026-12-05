# Pi, oh-my-pi and OpenCode

Select `--adapter pi` for either Pi or oh-my-pi (`omp`); select `--adapter opencode` for OpenCode. Select the adapter **on the pane that starts the harness**, not in a global shell profile. Its child inherits `ASTYNOMUX_ADAPTER`, `ASTYNOMUX_SOCKET` and `ASTYNOMUX_RUN`. Treat these as private. Do not copy a run's environment to another pane, to subagents' hooks or to a shared server. A new pane generation gets a new run binding.

## One-shot runs: no extension

Each of these harnesses already has a per-process JSONL output mode. Connect only stdout to `astynomux-cli ingest`; leave stderr separate. Examples in Bash, with the binaries on the daemon's `PATH`:

```sh
astynomux-cli create review --adapter pi -- bash -o pipefail -c \
  'omp --mode json -p "$1" | astynomux-cli ingest' bash 'Review the staged change.'
astynomux-cli create explain --adapter opencode -- bash -o pipefail -c \
  'opencode run --format json "$1" | astynomux-cli ingest' bash 'Explain this repository.'
```

For upstream Pi, replace `omp --mode json -p` with `pi --mode json`. The shell is just connecting two processes; other process runners can connect the same byte streams. The stream belongs to one invocation, not a directory of sessions. Never merge unrelated streams. These are **headless** commands: they consume native stdout for status, not for display. The interactive routes below leave the harness in control of the terminal. `watch` subscribers receive normalized state, not native JSON. Don't tee native records to a shared log: they can contain prompts, paths, tool arguments and credentials.

## Interactive omp (19.4.1)

Use an explicit extension so the normal TUI still owns stdin/stdout. `-e` loads one file; these are documented host callbacks, not a daemon plugin or a second classifier. Save this as a local `mux-omp.js`; pass its absolute path to `omp -e`. `astynomux-cli` must be on the **child's** `PATH` (or use its absolute path below).

```js
import { execFileSync } from 'node:child_process';

export default pi => {
  for (const kind of ['agent_start', 'turn_start', 'agent_end',
                       'auto_retry_start', 'auto_retry_end',
                       'tool_execution_start', 'tool_execution_end']) {
    pi.on(kind, (event, ctx) => {
      // omp also binds extensions to task agents and /tan clones.
      if (process.env.ASTYNOMUX_ADAPTER !== 'pi' || ctx.agent.kind !== 'main') return;
      if (kind.startsWith('tool_execution_') && event.toolName !== 'ask') return;
      execFileSync('astynomux-cli', ['hook'], {
        input: JSON.stringify(event), stdio: ['pipe', 'ignore', 'pipe']
      });
    });
  }
};
```

```sh
astynomux-cli create planning --adapter pi -- omp -e /absolute/path/mux-omp.js
```

Agent/turn start means work; an actual `ask` execution requests operator input, and its return resumes work. RPC hosts may also pass interactive `extension_ui_request` dialogs (select, confirm, input, editor, ask, form) from their own session; presentation-only RPC messages don't ask for input. The adapter does not drive RPC or answer dialogs. A scheduled retry or a yield specifically awaiting outside work is blocked, not a request to the operator. A terminal `agent_end` uses the final assistant stop reason: normal stop, model error, interruption or output limit. A turn end, continuation, intermediate tool result, child event or old error elsewhere in the transcript is not completion. Headless mode cannot open an interactive ask dialog. Don't infer a question from assistant prose.

References: [upstream Pi JSON event stream](https://github.com/earendil-works/pi/blob/main/packages/coding-agent/docs/json.md), [omp extension guide](https://github.com/can1357/oh-my-pi/blob/v19.4.1/docs/extensions.md), [omp lifecycle fields](https://github.com/can1357/oh-my-pi/blob/v19.4.1/packages/coding-agent/src/extensibility/shared-events.ts), [omp RPC stream vs. extension UI](https://github.com/can1357/oh-my-pi/blob/v19.4.1/docs/rpc.md). The `ctx.agent.kind` binding above is specific to omp, not required for stock Pi's private stdout stream.

## Interactive OpenCode (1.19.6)

`opencode run --format json` emits session-scoped `step_start`, `step_finish`, `text`, tool output and `error`; it **does not emit the interactive permission/question callbacks**. For a real TUI use OpenCode's **server plugin** `event({event})` hook. This is a directory-level bus even when the plugin is local. Filter by an **explicitly selected native session ID**, including for errors; do not adopt the first session seen, the newest log, every root session, a directory match, or a child session. Use one local OpenCode process per pane, not `--attach` to a shared server. The plugin below stays pinned to the named native session even if the TUI switches to another one. Launch a new pane for that other session instead.

Save as `mux-opencode.js` in the target project's `.opencode/plugins/`, or reference the file from a private OpenCode 1.19.6 `opencode.json` via `"plugin": ["/absolute/path/mux-opencode.js"]` and set `OPENCODE_CONFIG` for this launch. Do not install this as an unscoped global hook.

```js
import { spawnSync } from 'node:child_process';

const kinds = new Set([
  'message.part.updated', 'session.status', 'session.error',
  'permission.asked', 'permission.replied', 'question.asked', 'question.replied',
  'question.rejected', 'permission.v2.asked', 'permission.v2.replied',
  'question.v2.asked', 'question.v2.replied', 'question.v2.rejected'
]);

export const Mux = async ({client}) => ({
  event: async ({event}) => {
    const id = process.env.MUX_OPENCODE_SESSION;
    if (process.env.ASTYNOMUX_ADAPTER !== 'opencode' || !id ||
        event.properties?.sessionID !== id || !kinds.has(event.type)) return;
    if (event.type === 'message.part.updated' &&
        !['step-start', 'step-finish'].includes(event.properties.part?.type)) return;
    const run = spawnSync('astynomux-cli', ['hook'], {
      input: JSON.stringify(event), stdio: ['pipe', 'ignore', 'ignore']
    });
    if (run.status !== 0) await client.app.log({body: {
      service: 'astynomux', level: 'warn', message: 'Local hook delivery failed'
    }});
  }
});
```

Choose a session you own from `opencode session list`; use the **same ID** for both the native command and the plugin filter. For example, with `id` set to that exact value:

```sh
astynomux-cli create pair --adapter opencode -- env "MUX_OPENCODE_SESSION=$id" \
  opencode --session "$id"
```

A native step start is working. Asking permission or a question means waiting; its accepted reply resumes work. Rejection or retry is blocked. A `step-finish` with reason `tool-calls` is only the end of a model step; normal `stop` finishes the turn. A session error is not overwritten by subsequent busy/idle bookkeeping. Raw text, thought deltas, diffs, other sessions' updates, and general server failures are not pane-state evidence.

Pinned references: [plugin hook signature](https://github.com/anomalyco/opencode/blob/v1.19.6/packages/plugin/src/index.ts), [actual plugin event dispatch and scope](https://github.com/anomalyco/opencode/blob/v1.19.6/packages/opencode/src/plugin/index.ts), [JSON output and session filtering in `run`](https://github.com/anomalyco/opencode/blob/v1.19.6/packages/opencode/src/cli/cmd/run.ts).

The integrations use local stdin and the private Astynomux socket only. The harnesses' own model providers, plugins, updater and discovery features are separate: pointing Astynomux at a harness does **not** make that harness offline. For offline demonstrations, use isolated harness homes, explicitly select a loopback model endpoint, and enforce outbound restrictions at the OS boundary.
