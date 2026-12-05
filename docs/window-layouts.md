# Window layouts and single-file mods

Start the desktop with `astynomux --config /path/to/config.toml`. The directory **containing** that file is the desktop config root (normally `~/.config/astynomux/`). It contains:

| Path | Owner and purpose |
|---|---|
| `AGENTS.md` | Generated on startup by walking the callable `api` object in this build's QuickJS bootstrap. Read it before writing a mod. |
| `layout-v1.schema.json` | Generated JSON Schema for the [window document](../crates/plugins/src/window_config.rs). Associate it with `layouts/*.json` in your editor. Do not add a `$schema` property to the document. |
| `window.json` | Selection, e.g. `{"layout":"my-desk"}`. Changing the selection does not copy or rename the layout. |
| `layouts/<name>.json` | Complete window arrangement. `default.json` is shipped, not an editable override. |
| `mods/<name>.js` | One local API-v1 script. Newly discovered scripts are disabled. Enable a trusted script under **Settings → Plugins**; subsequent saves reload it. |
| `examples/agent-status.js` | Sample renderer source. Install it through **Settings → Plugins → Install** and enable `agent-status`. Edit the installed copy to reload it, not the example. |
| `plugins/` and `plugin-host/` | Installed plugins and host-owned consent/private data respectively. Standalone installed scripts such as `plugins/agent-status.js` reload on save. Manifest packages retain explicit reload and grants. |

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
- Optional `pane_grid.panes`: ordered, unique `owner.pane` references (up to eight, no `*`). In the grid slot the session surface comes first, then the available plugin tiles; they share that slot equally along `axis`. Missing or disabled providers collapse. For example, to place the installed agent board beside the session, set `"pane_grid": {"axis":"row","order":["grid","panels","browser"],"panes":["agent-status.board"]}`. Omit `panes` or set it to `[]` for the original layout.
- `panels`: ordered selectors. `mod:review.watch` means the local `watch` panel of `mods/review.js`; `desk.summary` means the `summary` panel of the installed `desk` package. `*` includes the remaining enabled mod panels. Unavailable providers do not create a blank panel. Use `[]` to omit the dock.
- Filenames and IDs use portable, lowercase plugin slugs. Limits: 16 KiB per layout, 128 panel selectors. The generated schema is the machine-readable grammar.

Moving the grid moves the session view, not the daemon's PTY split tree. Terminal, TSP and ACP conversation panes keep their sessions and input targets. `api.layouts.register` selects a plugin's own pane and panels; it does not change the window layout.

## Use the agent status board

1. In **Settings → Plugins**, enter the absolute path to `examples/agent-status.js` under your config root, choose **Install**, then **Enable**. It needs no permissions.
2. Choose **Pane: Agent status**, or **Menus… → Open agent-status · Agent status** in the workspace. Start or select an agent in the same daemon. Rows show session name, pane ID, activity state and model. **State not reported** and **Model not reported** mean no value is available. Unclassified ordinary shells and stopped agents are omitted. Above 60 agents, use **Next** and **Previous**.
3. To tile the board instead, add `"panes": ["agent-status.board"]` inside the selected layout's `pane_grid` and return to a session tab. Use `axis: "row"` for a side-by-side board or `"column"` for a vertical split. **Appearance** changes the board's frame and chip colors.

Ctrl+Tab and Ctrl+Shift+Tab cycle through tabs. Closing a board tab closes only the view, not any agent. The tab follows its `owner.pane` after reload; it shows an unavailable notice if the provider goes away. A renderer error affects only that pane. To repair or customize the board, save `plugins/agent-status.js`, not the example source.

## Save, refusal and recovery

Save an active layout or enabled mod to reload it; editor save-by-rename works too. Inactive layout edits never change the selection. Invalid layout JSON or a mod that fails during activation leaves the last working version in place. Fix the file and save again to clear the diagnostic. Disabling or deleting a mod unloads it; an uncaught error in a running timer or event callback stops that instance.

The desktop refuses edits to shipped files. Choose **Clone…** beside `layouts/default.json`, enter a new name, then choose **Use** beside the clone. Edit the clone; the desktop never overwrites an existing clone destination.

A mod uses the [same API v1](plugin-api-v1.md) and has neither exec nor network authority. `api.menus.register(id, title, [command, …])` adds a menu of the same instance's commands; a menu choice invokes a command with `null`. Panels and commands work across window layouts without a new runtime per layout. Read `AGENTS.md` for all served signatures and limits.

## Add a mod panel and menu

Save this as `mods/review.js` and enable **mod:review** under **Settings → Plugins**:

```js
const text = text => ({type: 'text', text});
api.panels.register('watch', 'Review monitor', text('Not reviewed'));
api.commands.register('mark', 'Mark reviewed', () => api.panels.set('watch', text('Reviewed')));
api.menus.register('review', 'Review actions', ['mark']);
```

Include `mod:review.watch` or `*` in the layout's `panels`. Choose **Menus… → mod:review · Review actions → Mark reviewed** to update the panel.
