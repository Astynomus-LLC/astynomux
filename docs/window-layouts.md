# Window layouts and single-file mods

Start the desktop with `astynomux --config /path/to/config.toml`. The directory **containing** that file is the desktop config root (normally `~/.config/astynomux/`). It contains:

| Path | Owner and purpose |
|---|---|
| `AGENTS.md` | Generated on startup by walking the callable `api` object in this build's QuickJS bootstrap. Read it before writing a mod. |
| `layout-v1.schema.json` | Generated JSON Schema for the [window document](../crates/plugins/src/window_config.rs). Associate it with `layouts/*.json` in your editor. Do not add a `$schema` property to the document. |
| `window.json` | Selection, e.g. `{"layout":"my-desk"}`. Changing the selection does not copy or rename the layout. |
| `layouts/<name>.json` | Complete window arrangement. `default.json` is shipped, not an editable override. |
| `mods/<name>.js` | One local API-v1 script. Newly discovered scripts are disabled. Enable a trusted script under **Plugins**; subsequent saves reload it. |
| `plugins/` and `plugin-host/` | Installed Prompt 1 packages and host-owned consent/private data respectively. Installed packages keep their explicit reload and grant workflow. Don't edit host state to enable a mod. |

## Layout schema v1

Clone **default** in the desktop, or copy its bytes to a fresh `layouts/my-desk.json`. Select **my-desk** in the desktop or write `{"layout":"my-desk"}` to `window.json`. Edit the clone. For example:

```json
{
  "version": 1,
  "sidebar": "right",
  "tabs": "bottom",
  "pane_grid": { "axis": "column", "order": ["panels", "grid", "browser"] },
  "panels": ["mod:review.watch", "*"]
}
```

All five top-level keys are required. Unknown keys, unsupported versions, repeated slots and repeated selectors are errors.

- `sidebar`: `left` or `right`; `tabs`: `top` or `bottom`.
- `pane_grid.axis`: `row` (left to right) or `column` (top to bottom). `order` is a permutation of `grid`, `panels`, `browser`. `grid` is the active session's existing pane grid or task surface. `browser` is the existing preview when open. An empty panel dock and a closed preview take no space.
- `panels`: ordered selectors. `mod:review.watch` means the local `watch` panel of `mods/review.js`; `desk.summary` means the `summary` panel of the installed `desk` package. `*` includes the remaining enabled mod panels. Unavailable providers do not create a blank panel. Use `[]` to omit the dock.
- Filenames and IDs use portable, lowercase plugin slugs. Limits: 16 KiB per layout, 128 panel selectors. The generated schema is the machine-readable grammar.

Moving the grid moves the native session surface, **not** the daemon's binary PTY split tree. Terminal, native TSP and ACP conversation panes keep their session and input targets. `api.layouts.register` is still Prompt 1's selection of a plugin's own pane and panels; it is not an on-disk window layout.

## Save, refusal and recovery

The desktop watches the config directory, `layouts/` and `mods/`. Ordinary writes and editors' save-by-rename both work. Editing an inactive layout does not steal selection. The host parses the selected document before replacing the live arrangement. An enabled mod gets a fresh QuickJS instance, resolved command references and the current normalized daemon snapshot before replacing its predecessor. A rejected edit cannot publish a half-registered panel or commit a candidate's private storage. Repair the file and save again; no restart or manual reload is needed. Disabling or deleting a mod unloads it. An exception from a later running timer/event callback keeps Prompt 1's stop-that-instance semantics.

Bundled bytes are authoritative for shipped layout and mod names. An external edit to a shipped copy is not loaded, even if the editor can write it. Clone to a **new** filename; the desktop never replaces a clone destination. The clean default is the only bundled layout here; authoring examples below are not installed mods.

A mod uses the [same API v1](plugin-api-v1.md) and has neither exec nor network authority. `api.menus.register(id, title, [command, …])` adds a menu of the same instance's commands; a menu choice invokes a command with `null`. Panels and commands work across window layouts without a new runtime per layout. Read `AGENTS.md` for all served signatures and limits.

Layout JSON is presentation, not executable code. The sidebar projects `DaemonClient::watch`, whose agent records come from `subscribe`; a state-aware mod uses `api.events.subscribe`. Replace on `subscribed`, upsert on `agent_event`, remove on `agent_cleared`, invalidate on `disconnected`. The [daemon](../PROTOCOL.md#agent-state-stream), not the desktop config, owns raw harness adapters.

## Repeat the live edit

1. Start from a private config directory with `data_dir = 'data'` and `socket_path = 'ipc/s'` on separate lines in `config.toml`. Launch the desktop. Open its newly written `AGENTS.md` and `layout-v1.schema.json` in a text editor. Create a terminal tab.
2. Save the following as `mods/review.js` and enable **mod:review** under **Plugins**. Return to the workspace. In the footer, choose **Menus… → mod:review · Review actions → Mark reviewed**.

   ```js
   const text = text => ({type: 'text', text});
   api.panels.register('watch', 'Review monitor', text('Revision A'));
   api.commands.register('mark', 'Mark reviewed', () => api.panels.set('watch', text('Reviewed')));
   api.menus.register('review', 'Review actions', ['mark']);
   ```

3. In **Plugins**, choose **Clone…** beside `layouts/default.json`, enter `my-desk`, and choose **Use** beside the new copy. Save the JSON arrangement above into the clone: tabs move below, the sidebar moves right, and the dock goes above the grid. Change `Revision A` to `Revision B` in the mod and save. No tab is closed or re-created.
4. Append `throw Error('bad edit');` to the mod and save. Try **Mark reviewed** again: the previous instance remains usable. Break the active layout JSON as well. Restore the files and save; the diagnostics clear.
5. Try to replace the contents of the shipped `layouts/default.json` with the alternative arrangement. The app refuses the edit; it is not an override of **default**. Restore the file from the bundled [default](../crates/plugins/src/window_config/default.json) or keep your changes in a separate editable clone.

## Observed in the running desktop

- **Layout save:** In one 1210 × 736 Linux/X11 window, saving `my-desk.json` by rename moved the sidebar from left to right, tabs from top to bottom, and the review panel from beside the grid to above it. [Before the save](window-layout-before.png) · [After the save](window-layout-after.png). Desktop PID `22895`, window `6291457`, session `1`, and its running panes `2` and `3` stayed the same. The [task surface and preview](window-layout-slots.png) also occupied their configured slots.
- **Mod save:** Editing the enabled script in place changed **Revision A: working** to [**Revision B: waiting_for_input**](window-mod-after.png) when the daemon classified a Pi `ask`. Selecting **Mark reviewed** changed the text to **Revision B: Reviewed**. These were local PTY inputs, not a model run.
- **Broken saves:** A throw during registration produced [**keeping last working mod**](window-mod-rejected.png). With that script still broken, malformed layout JSON produced **keeping last working layout 'my-desk'**. The previous mod still received `done` and its menu still worked. Repairing both files cleared the diagnostics and rendered **Revision B: done**.
- **Shipped-file refusal:** Replacing `layouts/default.json` externally produced [**refused edit to shipped file; clone first**](window-layout-refused.png). The manager offered **Clone…**, not **Use**, for the refused file. The new clone was byte-identical to the original shipped layout, not the edited disk copy. No script is shipped in this phase; the same refusal and clone path is covered for bundled mods by a test fixture.
- **Startup reference:** Fresh macOS and Linux config roots received byte-identical `AGENTS.md` and `layout-v1.schema.json`. The reference listed 17 callable methods; the runtime test compares their names and arities to a live QuickJS instance. A separate Draft 2020-12 validator accepted all 48 sidebar/tab/axis/slot permutations and rejected nine malformed variants.

macOS arm64 opened a native window; its pixel capture was unavailable. The images here are from the shipping Linux arm64 binary under X11. Windows x86-64 desktop and daemon cross-linked as PE executables; a Windows window, Windows save notifications, and a native Wayland session were not exercised.

## Regression commands

```sh
cargo build
cargo test
cargo test -p astynomux-plugins
cargo test -p astynomux-cli --test plugin_events
```

`plugin_events` starts a real daemon and a CLI in a real PTY. Its on-save case drives all five normalized states through a retained mod after a broken save, then checks the fresh subscription cut and clear after a corrected save. Test inputs are local protocol fixtures, not live model runs.

Reference model: Herdr's [installed agent guide](https://github.com/herdrdev/herdr-app/blob/master/defaults/AGENTS.md) and [config writer](https://github.com/herdrdev/herdr-app/blob/master/src/mods.rs). Astynomux uses its own schema, permissions and QuickJS API, not Herdr's mod format.
