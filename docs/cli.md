# Working from the CLI

The CLI connects to the same local daemon as the [desktop](desktop.md). Open the desktop, or start `astynomux-core` in a terminal for headless use. Examples assume the workspace’s `target/debug` directory is on `PATH`. If you use a custom [config](configuration.md), pass `--config PATH` before the subcommand.

`ssh-stdio` is the noninteractive bridge used by the [desktop’s SSH transport](desktop.md#direct-ssh). It connects once to the CLI’s usual socket, without starting a daemon. It takes no arguments: stdin and stdout are the protocol, not a terminal. For a manual check, pipe a newline-terminated `list` request into `ssh -T HOST astynomux-cli ssh-stdio`; do not allocate a PTY or use a login script that prints banners on stdout.

For a headless daemon, `astynomux-cli relay-keygen /pins/host.spki` creates an ML-DSA-65 identity in the current user's native keychain, exports only its public key and prints its SHA-256 fingerprint. Use the same OS account and unlocked credential store for `astynomux-cli [--config PATH] relay-serve HOST:PORT /pins/host.spki /pins/viewer.spki`. Both selector paths are absolute **public** SPKIs. Obtain the viewer pin independently; the selected viewer can control the daemon as its owner. Allow both fingerprints in the relay registry. No private-key file is read or written. For planned host-key rotation, generate a separate replacement, provision it as the viewer's trusted host pin, atomically allow the replacement and revoke the old fingerprint on the relay, then atomically replace `/pins/host.spki`. The running bridge checks both registry decisions before changing its signing identity. Already authenticated streams stay open. See [desktop relay setup](desktop.md#relay).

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

`message` delivers to a mailbox, not to the keyboard. The helper claims its task with `start-task` and returns its result with `report TEXT`. Use `inbox self` to replay and follow addressed mail. To transfer a task and its context to a new runtime, use `astynomux-cli handoff --help`; the [handoff contract](https://github.com/Astynomus-LLC/astynomux-core/blob/v0.1.0/PROTOCOL.md#handoff-v1) describes what crosses between worktrees.
