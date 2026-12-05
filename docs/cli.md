# Working from the CLI

The CLI connects to the same local daemon as the [desktop](desktop.md). Open the desktop, or start `astynomux-core` in a terminal for headless use. Examples assume the workspace’s `target/debug` directory is on `PATH`. If you use a custom [config](configuration.md), pass `--config PATH` before the subcommand.

## Create, attach and detach

```sh
astynomux-cli create review --repo .   # prints the session ID
astynomux-cli list
astynomux-cli attach 1                 # substitute the returned ID
```

`--repo .` creates a linked worktree and a new branch named `review` from the checkout’s `HEAD`. Omit it for a plain shell. To launch another program, append `-- PROGRAM [ARG ...]`. Use repositories you trust: Git checkout filters and the program run as you.

Press **Ctrl-]** to detach without stopping the process. Two clients can attach to the same pane. `inspect ID` shows pane IDs and process state; `attach ID PANE` selects a specific pane. `split ID horizontal` adds a pane on the right; `vertical` adds one below. `send ID TEXT` types literal text without adding Enter.

After a daemon restart, attach to read the retained screen or run `respawn ID [PANE]` to start the saved command again. `kill ID` stops the session but leaves its worktree, branch and files in place.

## Launch an agent and follow its status

Install and configure the harness first. To open a native conversation in the desktop, choose an existing directory (`--cwd`) or a fresh worktree (`--repo`):

```sh
astynomux-cli create-acp edits --cwd . --adapter claude
astynomux-cli create-acp review-api --repo . --adapter codex
astynomux-cli create-acp notes --cwd . -- gemini --acp
```

`astynomux-cli watch` prints a snapshot of agent states, then live changes, as newline-delimited JSON. To get status directly from a terminal harness rather than its visible screen, connect a [Claude or Codex adapter](claude-codex.md) or a [Pi or OpenCode adapter](pi-opencode.md).

## Delegate and receive results

Run these commands **inside a session** so `self` addresses the current pane’s session:

```sh
worker=$(astynomux-cli helper self balance-check pi 'Calculate the ledger balance.')
astynomux-cli message self "$worker" 'Use ledger.txt from your worktree.'
astynomux-cli wait-report self "$worker"
```

`message` delivers to a mailbox, not to the keyboard. The helper claims its task with `start-task` and returns its result with `report TEXT`. Use `inbox self` to replay and follow addressed mail. To transfer a task and its context to a new runtime, use `astynomux-cli handoff --help`; the [handoff contract](../PROTOCOL.md#handoff-v1) describes what crosses between worktrees.
