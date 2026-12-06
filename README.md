# Astynomux

A local workspace for coding agents and terminals. Give each task a Git worktree, see which agent needs an answer, and review its changes beside the running app.

[Quick start](#quick-start) · [Desktop guide](docs/desktop.md) · [CLI guide](docs/cli.md) · [Configuration](docs/configuration.md)

![Astynomux showing a worktree diff beside a phone-width preview of the local app](docs/screenshots/worktree-review.png)

## Quick start

From the workspace root, with stable Rust and the [native build dependencies](docs/desktop.md):

```sh
cargo build --locked
./target/debug/astynomux
```

On Windows, run `target\debug\astynomux.exe`. The default build produces the desktop, CLI, and the matching headless daemon from the [pinned core release](https://github.com/Astynomus-LLC/astynomux-core/releases/tag/v0.1.0). Keep the binaries together. The desktop starts the local daemon if needed. Click **+** for a shell, or create a session from another terminal to work on a separate branch:

```sh
./target/debug/astynomux-cli create review --repo .
```

Select **review** in the sidebar. Run your agent in the pane, then open **Changes** to inspect its patch. Closing the tab or quitting the desktop leaves the session running. Restarting the *daemon* restores the layout and retained content, not the processes.

## Working with agents

- **Find the next question.** Select an agent under **Needs you** to jump to the pane waiting for input, even if its tab is closed.
- **Use the right interface.** Keep a harness in its own terminal UI or use a native conversation with a composer, model picker and permission prompts when the harness supports them.
- **Check the result.** Review changed files in the session’s worktree and open its local dev server in the browser preview. With `gh` configured, you can open a pull request from the same view.

![A native omp conversation with its reply, composer and model picker inside an Astynomux pane](docs/screenshots/native-conversation.png)

## Go further

- **Reach another machine:** [Direct SSH](docs/desktop.md#direct-ssh) or [end-to-end encrypted relay](docs/desktop.md#relay)
- **Connect agent status:** [Claude Code and Codex](docs/claude-codex.md) · [Pi, oh-my-pi and OpenCode](docs/pi-opencode.md)
- **Customize the desktop:** [Layouts and mods](docs/window-layouts.md) · [Session Pulse: jump to the next waiting agent](docs/plugin-api-v1.md#session-pulse) · [Plugin API](docs/plugin-api-v1.md)
- **Build a client:** [Headless daemon](https://github.com/Astynomus-LLC/astynomux-core) · [Socket protocol](PROTOCOL.md) · [Checkpoint and recovery](PERSISTENCE.md)
- **Build a relay transport:** [Shared frame and endpoint protocol](docs/relay-protocol.md) · [What the forwarder sees](docs/relay-metadata.md)

## Releasing the desktop and core

- **Core fix:** develop and test it in `Astynomus-LLC/astynomux-core`. Set the core package version, push the matching `vX.Y.Z` tag, and publish the draft after all native assets are built and verified. A compatible core-only release does not require a desktop release.
- **Adopt a core release:** update the exact core `version` and Git `tag` in this workspace's `Cargo.toml`, refresh `Cargo.lock`, and test the desktop, CLI and bundled daemon together. Do not move a published tag or copy daemon sources into this repository.
- **Desktop release:** set the desktop workspace version independently, tag it, and publish the completed desktop draft. Its archive contains the desktop, CLI and daemon built from the lockfile. The [relay](https://github.com/Astynomus-LLC/astynomux-relay) has a separate release cycle.
