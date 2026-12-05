# Phase 1 orchestration: observed acceptance

These runs used the real daemon, filesystem socket, CLI and PTYs on macOS arm64. Claude Code 2.1.325 and oh-my-pi 19.4.1 made inference requests to a local `llama-server` serving Qwen2.5-3B-Instruct Q4_K_M. The [Rust demo driver](../crates/cli/examples/local_harness_proof.rs) gave them a private home, no user credentials, and a macOS sandbox denying off-host IP connections. The model returned its own answers; there was no scripted model endpoint. The inference server and capture wrapper are test equipment, not daemon components.

## Handoff: Claude Code → oh-my-pi

Claude session **1**, branch `audit`, used Bash to subtract 17 reserved units from 53 on hand. It wrote the result to **untracked** `available.txt` and answered: “The count of available stock is 36, and it's recorded in the file available.txt.” That actual answer was the context summary. The new task was to pack four units per carton and explain both the inherited work and what remained.

`handoff` launched omp in session **3**, branch `packing`. The driver read `36` from the transferred file in the separate recipient checkout. The receiver, which had no tools enabled, answered:

> The completed audit states that there are 36 units of inventory available, and the remaining packing task is to pack these units into 9 full cartons.

Nine was **not** in the payload. The observed answer came from the receiving process's stdout, not from `inspect`, its argv, or a terminal echo.

## An ordinary coordinator and two addressed mailboxes

Claude session **5** used its own Bash tool to run `astynomux-cli helper self counter claude ...`, send the batches, and run `astynomux-cli wait-report self` with the returned ID. Helper **7** ran the supplied tally command in its own worktree: acknowledge the task, read two deliveries, add their counts with `jq`, and submit the result with `astynomux-cli report`. The tally recipe contained neither the batch values nor their answer.

| Replayed mailbox | Sequence 1 | Sequence 2 |
|---|---|---|
| Helper 7 | From 5: `[12,7]` | From 5: `[24]` |
| Coordinator 5 | From 5: `private to foreman` | From 7: report `43` |

The coordinator's `received.json` contained the helper's **pane 8**, `previous: "working"`, `state: "done"`, `source: "claude"`, and report `"43"`. `inspect 7` returned the identical transition. The coordinator answered: “The actual total reported by your helper is 43.” A second report attempted after Done was rejected with `conflict`; it did not replace the first report. These were two agent processes using the public CLI, not an external driver sending a report on their behalf.

## Unattended scheduled run

A separate daemon loaded `inventory`, `cron = "* * * * *"`, `harness = "pi"`. Its declared task was to count six cartons of eight. **No client connected** before the scheduled omp process wrote its answer. The UTC slot was `1796247960`; session **1** was created at `1796247960130` ms, **130 ms after** the minute boundary. `inspect` showed the declared task as the final argv element and the worktree/branch `inventory-1796247960`. The model answered: “The inventory total is 48.0 as there are six full cartons holding eight units each.”

The `scheduled` regression separately tested real downtime with a deterministic Git workload, not model inference. After restart the daemon logged `schedule review: missed slot(s) ... during downtime; skipped`. The missed slot's branch was absent and the saved next occurrence was in the future. A missing-repository launch failure was also logged; the next valid slot ran without a client rearming it.

## Reproduce

```sh
cargo build
cargo test
cargo run --bin astynomux-torture -- --seed 42
# Show just the new wire, PTY and clock regressions and their receipts:
cargo test -p astynomux-cli --test handoffs --test mailboxes --test coordinator --test scheduled -- --nocapture
```

For the real-model demos, on macOS with installed `omp`, `claude`, Git, `/usr/bin/jq`, an upstream [llama.cpp b12931](https://github.com/ggml-org/llama.cpp/releases/tag/b12931) server and local [Qwen GGUF weights](https://huggingface.co/Qwen/Qwen2.5-3B-Instruct-GGUF):

```sh
cargo run -p astynomux-cli --example local_harness_proof -- \
  "$LLAMA_SERVER" "$MODEL_GGUF" "$(command -v omp)" "$(command -v claude)"
cargo run -p astynomux-cli --example local_harness_proof -- \
  "$LLAMA_SERVER" "$MODEL_GGUF" "$(command -v omp)" "$(command -v claude)" --schedule-only
```

Pass local absolute paths for the server and weights. Each invocation prints its private evidence directory: native `session-*.stdout`, extracted answers, worktrees and `daemon.log`. The second command waits for the next actual UTC minute. Normal `cargo test` needs neither weights nor harness accounts.

## Phase 2 handoff

* The existing agent stream describes **panes and generations**, not session-level durable results. Use `subscribe` for state and a separate `inbox` for addressed content. A report contains the same Done event plus the result; terminal attach remains 1.0. A native adapter selection is not automatic hook installation.
* The existing worktree contract assigns the session name as the branch. The payload identifies the **source**; the recipient edits a distinct checkout. Handoff requires a quiescent source, not a filesystem transaction concurrent with external writers. Submodules and unsupported index states are refused. Pre-1.3 checkpoints lack the original fork commit; supply relevant committed paths for those trees.
* Restart restores stopped panes and their launch recipes, not old activity, mailbox cursors or reports. Scheduled slots are claimed before launch: no replay backlog, but not an exactly-once execution guarantee.
* The first free-form helper omitted its report argument, and a more elaborate shell prompt produced a malformed tool command. Neither counted as a completed delegation. The successful model run used explicit CLI instructions and a local inventory recipe; it does not establish that arbitrary models always report successfully.

**Phase 1 passes its specified acceptance bar** on the tested host: 131 tests passed, zero failed, plus the live VT torture and the demonstrations above. Linux and Windows targets were compile-checked, not run natively. No real Codex/OpenCode handoff pair or Phase 2 GUI is claimed here. See [protocol 1.3](../PROTOCOL.md) and [checkpoint 1.3](../PERSISTENCE.md) for the contracts.
