# Desktop plugin API v1

A plugin runs in the desktop, not in a daemon session. API v1 may gain calls and optional fields; changing an existing call or required field needs a new major version. The desktop does not execute unknown API versions.

Scripts run in embedded [QuickJS](https://bellard.org/quickjs/), with ordinary JavaScript and JSON but no Node, browser globals or module loader. Each instance has its own heap and execution budget on a desktop worker.

## Installation and lifecycle

In **Settings → Plugins**, enter the path to a package folder or standalone `.js` file and choose **Install**. The desktop copies the manifest and entry script to `plugins/<id>/` beside the selected daemon config. A standalone `plugins/<id>.js` uses its filename stem as its ID, API 1 and **no permissions**. Use a package to request privileges. If you place it in the installation folder yourself, choose **Discover**.

- A new install is disabled. **Enable** runs the entry script once, collects its registrations, resolves local references, then publishes them together. A malformed package is diagnosed by name. Conflicting IDs are excluded; a conflicting shortcut fails activation rather than taking another plugin's key.
- **Disable** unloads the instance. **Reload** rereads an installed package. Saving a standalone `plugins/<id>.js` now triggers discovery automatically; a changed enabled script starts a fresh instance, seeded with current daemon cuts. Manifest package subdirectories are not watched. Editing the install source does not edit the installed copy. [Mods and layouts](window-layouts.md) have their own on-save lifecycle. Uncaught event/timer errors stop that instance; command errors go to the caller. Renderer errors are pane-local.
- **Grant** is a trusted desktop confirmation for *one declared permission*, not a JS function. **Revoke** and grant changes recreate the instance, so a saved function cannot retain an old capability. A stale command or consent gesture is refused. `plugin-host/policy.json` is outside packages; consent is bound to the installed ID, manifest and exact JS bytes. Discovering an edit clears old grants, even if later rolled back. An explicit reinstall starts disabled and untrusted. The private store is separate, keyed by plugin ID.
- One desktop holds the plugin-host writer lock per config folder. Another desktop can still use daemon sessions without running a duplicate plugin/sync client. **Discover** retries once the lock is free. Use a config directory owned by the desktop user; the host does not defend against a separate program already running with that user's file permissions.

Namespaced IDs use `[a-z][a-z0-9-]{0,47}`, excluding Windows device names. The entry is one such filename plus `.js` (no directory components). Limits: 128 installation entries, 16 KiB manifest, 256 KiB UTF-8 script. Package import trees, symlinks and auxiliary files are not executable inputs. The manifest API version is independent of the daemon wire version.

## What an author writes

`manifest.json` in a local folder:

```json
{"api_version":1,"id":"desk","name":"My desk","entry":"main.js","permissions":[]}
```

`main.js` (an API example, not a bundled plugin):

```js
const text = text => ({type: "text", text});
const button = {type: "button", label: "Count", command: "count", args: null};
let count = api.storage.get("count") ?? 0;
api.commands.register("count", "Count", args => {
  api.storage.set("count", ++count);
  api.panels.set("summary", text(String(count)));
  api.status.set("counter", String(count));
  return count;
});
api.keys.bind("ctrl-alt-k", "count");
api.panels.register("summary", "Summary", text(String(count)));
api.panes.register("desk", "Desk", {type: "column", children: [text("My desk"), button]});
api.status.register("counter", "Count", String(count));
api.themes.register("violet", "Violet frame", {accent: "#bd9cff"});
api.layouts.register("desk", "My workspace", {pane: "desk", panels: ["summary"]});
api.events.subscribe(frame => {
  if (frame.type === "agent_event") api.panes.set("desk", {
    type: "row", children: [text(frame.event.state), button]
  });
});
```

Registrations belong to one enabled instance. Commands take one JSON argument and may return JSON. Buttons and shortcuts can target only commands of the same plugin. Publish panel, pane and status updates with `set`; painting never runs JS. Native UI nodes are data, not HTML or terminals. Plugin layouts select local panes and panels; use a [window layout](window-layouts.md) to arrange the workspace. Themes change the frame, not terminal colors or transcripts.

**Call details.** `api.version` is `1`. All functions are synchronous; register commands, shortcuts, subscriptions, timers and providers at top level. Callbacks may change existing panel/pane/status values. Each `register(id,title,…)` ID is local to that capability in that plugin. `keys.bind(chord,command)` accepts one `ctrl-alt-` letter or digit (`w` is reserved); binding a command does not grant a shell action. Command buttons accept optional JSON `args` (default `null`); a shortcut supplies `null`. The trusted command editor accepts a JSON argument, not shell syntax.

A layout takes `{pane: id|null, panels: [id,…]}` (no duplicate panels). `row`/`column` take ordered `children`; a `button` takes `label,command,args?`; `text` takes a string `text`. A tree has at most 256 nodes and 16 levels. The frame color dictionary uses `#rrggbb` and these roles: `canvas`, `strip`, `surface`, `selected`, `edge`, `ink`, `muted`, `focus`, `faint`, `accent`, `teal`, `working`, `attention`, `done`, `blocked`, `error`. Missing roles use the desktop palette; a plugin cannot theme the grant dialog. No markup or network resources are resolved from any presentation value.

`api.menus.register(id,title,commands)` presents 1–128 distinct local command IDs in order. A selection dispatches the command with `null`. An invalid target prevents activation. For the function list generated by your installed runtime, read `AGENTS.md` beside your config file.

## Native pane renderer v1

`api.panes.registerRenderer(id, title, 1, render)` registers a pane at initialization. The integer is the **element contract version**, independent of the manifest and wire versions. `render()` is a synchronous QuickJS callback on the plugin worker. Return one complete JSON tree. The host checks the entire result before publishing it; a throw, interrupt or invalid element produces a native error in that pane rather than a partial tree. GPUI paints published data, never guest code. A later successful render replaces the error.

```js
let latest = null;
api.events.subscribe(f => {
  if (f.type === "subscribed") latest = f.states.at(-1) ?? null;
  if (f.type === "agent_event") latest = f.event;
  if (f.type === "disconnected" ||
      (f.type === "agent_cleared" && latest?.pane === f.pane)) latest = null;
});
api.panes.registerRenderer("latest", "Last observation", 1, () => latest
  ? {type: "list", children: [{type: "row", children: [
      {type: "text", text: "Pane " + latest.pane},
      {type: "status_chip", state: latest.state}
    ]}]}
  : {type: "text", text: "No observation"});
```

`list` takes ordered `children`; `status_chip.state` accepts `working`, `waiting_for_input`, `done`, `blocked` or `error`. Chips use the desktop's labels and semantic colors. Renderers can also return `text`, `button`, `row` and `column` nodes. Keep the tree within the node, depth and guest JSON limits; page large datasets.

The [agent status board](../crates/plugins/examples/agent-status.js) combines activity events with `api.events.subscribeRoster(fn)`. The roster callback receives a **replacement array** of running panes: `{session, pane, name, agent, model}`. IDs are decimal strings; `name` is the session name, `agent` identifies a configured agent launch (not its activity), and `model` can be `null`. Roster and activity updates arrive independently. See [Use the agent status board](window-layouts.md#use-the-agent-status-board) to install it or tile it beside a session.

## State and authority

`api.events.subscribe(fn)` consumes the daemon's normalized stream. First `subscribed` with `states` (replace), then `agent_event` with `event` (upsert), or `agent_cleared` with `session,pane` (remove). On loss, `disconnected` invalidates the cut; resubscription replaces it, even when empty. See [the actual wire model](../PROTOCOL.md#agent-state-stream). Session and pane IDs and `timestamp_ms` are **decimal strings** here because JavaScript numbers cannot represent every wire u64. There is no replay cursor or synthetic idle transition.

`api.storage.get(key)` returns JSON or `null`; `api.storage.set(key,value)` atomically saves plugin-private JSON outside the installed package. `api.timers.every(milliseconds, fn)` schedules a serial, coalescing callback while enabled, including when no daemon events arrive. Disabling drops all JS state, hooks, timers, registrations and views; storage survives.

`api.network.request({method,url,headers?,body?})` returns `{status,body}` (text). It requires the manifest's `network` permission **and** a separate user grant. No platform HTTP client, socket, import loader, environment, process object, daemon control, browser bridge or filesystem API is exposed to JS. No requests are made by the plugin host on its own.

`api.exec.run(argv, stdin?)` returns `{code,stdout,stderr}`. Exec requires a declaration and a user grant. An arbitrary native program also needs the independent network declaration and grant: once started with the user's OS authority, it can open sockets and access user files. Do not grant both to code you do not trust with that authority. For exec without network, v1 supports audited offline Git invocations: `["git","--version"]` and `["git","hash-object","--stdin"]`; no flags, filenames or environment come from a plugin on this path. The latter hashes the supplied text without writing an object. A generic native child is **not** a portable network sandbox.

HTTP accepts `GET`, `HEAD`, `OPTIONS`, `DELETE`, and `POST`/`PUT`/`PATCH` with an optional UTF-8 body; headers may include an explicit `Authorization` value. No implicit credentials, cookies, environment proxy, redirection or `file:`/Unix-socket transport. HTTP status, including non-2xx, is data; permission, transport and limit failures throw. Requests and responses are capped at 64 KiB of body. Exec takes literal argv and optional UTF-8 stdin (64 KiB); stdout and stderr together are limited to 64 KiB. Offline Git requires system Git. Other programs require a system executable name or an absolute path, not plugin-relative lookup. Revocation stops **future host calls**; it cannot undo a completed external action.

Each QuickJS runtime has a 16 MiB heap limit and 256 KiB stack limit. Turns have a 250 ms JS execution budget and a 3 s total deadline, checked at VM safe points and broker boundaries; this is not a real-time OS guarantee. Up to 128 registrations per instance, including 16 hooks and 16 timers; timer intervals are integers from 1,000 to 2,147,483,647 ms. No promises/jobs. A turn may make at most 256 host calls, 32 of them broker calls. Guest JSON crossing into the host is limited to 256 KiB. The private store permits 128 keys and 256 KiB total, not paths or ambient file I/O.

Before the first successful subscription there may be no snapshot: a failed attempt can deliver `disconnected` first. A newly enabled listener gets the current snapshot before its first delta. Hooks do not expose raw PTY, ACP, TSP or mailbox traffic. A `network` grant allows HTTP services reachable by the user, including localhost; it is not an origin allowlist. Private JSON storage is not an OS keychain.
