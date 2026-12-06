# Window layouts, single-file mods and the gallery

Start the desktop with `astynomux --config /path/to/config.toml`. The directory **containing** that file is the desktop config root (normally `~/.config/astynomux/`). It contains:

| Path | Owner and purpose |
|---|---|
| `AGENTS.md` | Generated on startup by walking the callable `api` object in this build's QuickJS bootstrap. Read it before writing a mod. |
| `layout-v1.schema.json` | Generated JSON Schema for the [window document](../crates/plugins/src/window_config.rs). Associate it with `layouts/*.json` in your editor. Do not add a `$schema` property to the document. |
| `window.json` | Selection, e.g. `{"layout":"my-desk"}`. Changing the selection does not copy or rename the layout. |
| `layouts/<name>.json` | Complete window arrangement. `default.json` is shipped, not an editable override. |
| `mods/<name>.js` | One local API-v1 script. Newly discovered scripts are disabled. Enable a trusted script under **Settings → Plugins**; subsequent saves reload it. |
| `examples/agent-status.js` | Sample renderer source. Install it through **Settings → Plugins → Install** and enable `agent-status`. Edit the installed copy to reload it, not the example. |
| `examples/session-pulse.js` | Installable [Session Pulse](plugin-api-v1.md#session-pulse): one command, a sidebar activity panel and a waiting-session count. No permissions. |
| `layouts/kanban.json` | Shipped board layout. Choose **Use** to apply it, or **Clone…** to make an editable layout. |
| `mods/longest-waiting.js` | Shipped, disabled mod. Enable to add **Focus longest-waiting session** to Commands and the Attention menu. |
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

Enable named providers **before** selecting or editing a layout that uses them. The validator resolves exact `owner.pane` and `owner.panel` registrations, not daemon session/pane numbers. If an already-displayed provider unloads, its tile still collapses. `*` needs no provider.

- `sidebar`: `left` or `right`; `tabs`: `top` or `bottom`.
- `pane_grid.axis`: `row` (left to right) or `column` (top to bottom). `order` is a permutation of `grid`, `panels`, `browser`. `grid` is the active session's existing pane grid or task surface. `browser` is the existing preview when open. An empty panel dock and a closed preview take no space.
- Optional `pane_grid.panes`: ordered, unique `owner.pane` references (up to eight, no `*`). In the grid slot the session surface comes first, then the available plugin tiles; they share that slot equally along `axis`. Missing or disabled providers collapse. For example, to place the installed agent board beside the session, set `"pane_grid": {"axis":"row","order":["grid","panels","browser"],"panes":["agent-status.board"]}`. Omit `panes` or set it to `[]` for the original layout.
- `panels`: ordered selectors. `mod:review.watch` means the local `watch` panel of `mods/review.js`; `desk.summary` means the `summary` panel of the installed `desk` package. `*` includes the remaining enabled mod panels. Unavailable providers do not create a blank panel. Use `[]` to omit the dock.
  Enabled installed-plugin panels not explicitly docked appear beside the attention queue in the session sidebar. Moving one into the dock does not add a second copy to the sidebar.
- Filenames and IDs use portable, lowercase plugin slugs. Limits: 16 KiB per layout, 128 panel selectors. The generated schema is the machine-readable grammar.

Moving the grid moves the session view, not the daemon's PTY split tree. Terminal, TSP and ACP conversation panes keep their sessions and input targets. `api.layouts.register` selects a plugin's own pane and panels; it does not change the window layout.

## Kanban and the attention command

In **Settings → Plugins**, choose **Use** beside `layouts/kanban.json`. The [layout](../crates/plugins/examples/kanban.json) places a five-column board above the session grid. In any layout, set `pane_grid.agent_board` to `"above"` or `"below"`; omit it or use `"hidden"` for no board. The grid remains usable. Click a card to focus its pane.

A card represents a session, not each split. It uses the same representative pane as the sidebar: waiting for input takes precedence over working, error, blocked, then done. Within one state, prefer the daemon-focused pane, then the lowest pane ID. A session with no reported state stays in the sidebar, not in an invented column. Clearing a pane, replacing the subscription snapshot, or disconnecting removes stale state.

Enable **mod:longest-waiting**, open **Commands**, type `longest`, and press Enter. The [single script](../crates/plugins/examples/longest-waiting.js) focuses the pane with the oldest current `waiting_for_input` observation, even if another split in the session is selected. The **Attention** menu runs the same command. Ties use numeric session ID, then pane ID; if nobody is waiting it leaves focus alone. This is not Session Pulse’s *next* command, which cycles in ID order.

For an editable pair, clone both files, select the cloned layout, and enable the cloned mod instead of the shipped one. For example, change `"above"` to `"below"` or change the command title and save. Neither change requires restarting.

![Live board, palette focus, and a session moving from waiting to working](screenshots/kanban-focus.gif)

In this Linux/X11 run, six real daemon sessions ran local `astynomux-cli ingest` producers (not model inference). Birch was working; cedar and willow were waiting; maple was done; alder was blocked; spruce was in error. From birch, the filtered palette command opened cedar, the older wait. Sending cedar `agent_start` moved its card to working without a click. **Menus… → Attention → Focus longest-waiting session** then opened willow. Saving a cloned mod with the command title **Review oldest question** changed the searchable command without restarting.

## Browse or publish to the gallery

Open **Settings → Plugins** and open the gallery. The desktop asks GitHub for public repositories with the `astynomux-layout` and `astynomux-mod` topics. Opening Settings alone does not search. There is no hourly client job, login, install report or analytics. GitHub receives the listing requests and, only when you press Install, a request for that file. An empty result is not a bundled catalog.

**To publish:** give the repository a portable lowercase name (for example, `review-desk`). Commit `layouts/review-desk.json` on its default branch and set the **astynomux-layout** topic. For a mod, commit `mods/review-desk.js` and set **astynomux-mod**. A repo can publish both. Use one entry of each kind per repo; the filename matches the repo, not its owner. A tag is discoverability, not endorsement. GitHub Search exposes at most 1,000 results per topic.

**To install:** select an entry in the gallery, or enter the same local `*.json` or `mods/<name>.js` path under **Install from file**. Both call the local installer. It validates the source, refuses an occupied destination, copies those bytes into the config folder, then selects the layout or leaves the new mod **disabled**. No repo checkout, build step, or imported manifest. A layout referring to a missing provider is refused; install and enable that provider first. For an ordinary standalone plugin rather than a mod, use a `.js` source outside `mods/`.

**Gallery verification:** the live GitHub browser returned **No tagged public layouts or mods found**. To exercise installation without publishing a repository, the GPUI integration test uses a loopback HTTP publisher. Opening Plugins issued no request; opening the gallery listed `community/bottom-tabs` and `community/checklist`; installing them downloaded one file each. The layout moved the rendered tab bar to the bottom, and the mod appeared disabled. Installing the same layout bytes from a local file in the Linux window reported **Installed and selected layout bottom-tabs** and moved its tabs to the bottom too.

Run `cargo test -p astynomux plugin_ui::gallery` for discovery, refusal and install cases, `cargo test -p astynomux plugin_ui::interaction` for board, palette and menu interactions, or `cargo test` for the whole workspace, including the daemon suites.

## Use the agent status board

1. In **Settings → Plugins**, enter the absolute path to `examples/agent-status.js` under your config root, choose **Install**, then **Enable**. It needs no permissions.
2. Choose **Pane: Agent status**, or **Menus… → Open agent-status · Agent status** in the workspace. Start or select an agent in the same daemon. Rows show session name, pane ID, activity state and model. **State not reported** and **Model not reported** mean no value is available. Unclassified ordinary shells and stopped agents are omitted. Above 60 agents, use **Next** and **Previous**.
3. To tile the board instead, add `"panes": ["agent-status.board"]` inside the selected layout's `pane_grid` and return to a session tab. Use `axis: "row"` for a side-by-side board or `"column"` for a vertical split. **Appearance** changes the board's frame and chip colors.

Ctrl+Tab and Ctrl+Shift+Tab cycle through tabs. Closing a board tab closes only the view, not any agent. The tab follows its `owner.pane` after reload; it shows an unavailable notice if the provider goes away. A renderer error affects only that pane. To repair or customize the board, save `plugins/agent-status.js`, not the example source.

## Save, refusal and recovery

Save an active layout or enabled mod to reload it; editor save-by-rename works too. Inactive layout edits never change the selection. Invalid layout JSON or a mod that fails during activation leaves the last working version in place. Fix the file and save again to clear the diagnostic. Disabling or deleting a mod unloads it; an uncaught error in a running timer or event callback stops that instance.

Recovery survives a desktop restart. A rejected save does not overwrite the authored file. The desktop reports which layout or mod it kept; **Revert** restores the working version without a trip to the editor. With no working version, the fallback is the shipped default layout or no contribution from the failed mod. A thrown renderer is different: the error occupies its pane and does not retry on each event. Repair the installed script, check it, then reload it.

### Check a file without applying it

```sh
astynomux check ./layouts/review.json
astynomux --config /path/to/config.toml check ./mods/review.js
```

The desktop binary (not `astynomux-cli`) prints `FILE: OK` and exits zero on success. Failures go to stderr and exit non-zero. In the command palette choose **Check** and supply the file path. Neither path executes the script, starts an agent, makes a network request or changes permissions. Use the same config root as the desktop: CLI checks use its last published pane/panel inventory. A fresh config has no plugin surfaces.

With the app closed, a changed or removed provider cannot satisfy a reference using stale registrations. Enable the new version in the desktop first. For a manifest package, check its declared entry script, its `manifest.json`, or its directory.

| Input | Refusal |
|---|---|
| Malformed JSON, missing or unknown property, duplicate key, wrong type, enumeration or version | `file:line` and the offending key, value or syntax error. Correct syntax first if the document cannot be parsed. |
| Incomplete/repeated grid order, malformed or duplicate selector, too many tiles or panels | The failed constraint from the native window schema. |
| Named pane/panel not registered by a live provider | Missing reference at the selector, including its owner. |
| Uncheckable JavaScript | Aliased or computed host paths, dynamic code generation and module imports are refused. Literal-string member names and spread arguments to a named method work. A statically missing required argument names the served signature. |
| Invalid JavaScript | Parser diagnostic at the source line. |
| Unknown API group/member or indirect host API access | The invalid or unresolvable host access, including inside callbacks and unexecuted branches. Use a direct `api.group.method(...)` call. |
| `api.exec` / `api.network` operation without the matching package declaration | The operation and missing permission. Single-file mods and installed standalone scripts cannot declare either permission. A package declaration alone is **not** a user grant for execution. |
| Source previously observed failing in a renderer | The pane failure. Edit the source and check the repaired bytes. |

`check` is static: success does not promise a callback will run successfully on future agent data. Initialization, local contribution references, key conflicts, renderer output and user grants remain enforced by the running host. `window.json` is the selection file, not a layout document.

From the repo root, `cargo test -p astynomux --test check` exercises the CLI, `cargo test -p astynomux-plugins` exercises validation and recovery, and `cargo test -p astynomux plugin_ui::validation_interaction` exercises the GPUI controls.

**Observed in the Linux desktop:** saving a syntax error at `probe.js:2` left the [working board and its sibling](screenshots/validation-last-working.png) visible. Clicking **Revert** restored the original bytes. A later timer caused a [line-3 renderer error in the board](screenshots/validation-render-quarantine.png); the sibling continued updating. After checking the repair and reloading, the [board rendered again](screenshots/validation-repaired.png). The [palette check](screenshots/validation-check.png) shows errors from an external file whose path contains a space.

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
