# Desktop plugin API v1

A plugin runs in the desktop, not in a daemon session. Its contract is the `api` object and the data below, not GPUI entities, harness hooks, or Rust module paths. A change to an existing call, its meaning, or a required field needs a new API major; v1 may gain optional fields and new calls. Unknown manifest API versions do not execute.

**Runtime:** embedded [QuickJS](https://bellard.org/quickjs/) through the Rust [`rquickjs` 0.12.2](https://docs.rs/rquickjs/0.12.2/rquickjs/) bindings. Authors get ordinary JavaScript, closures and JSON without Node, browser globals, an external interpreter or a module loader. Each instance has its own heap and interrupt budget; a dedicated desktop worker owns it, never the GPUI render thread. The host and all integrations are Rust; the bundled interpreter is C. This is a better fit here than a system JS engine (different embeddings on three platforms) or a general-purpose native extension ABI (ambient OS authority).

## Installation and lifecycle

Open **Plugins** in the desktop. Enter the path to the source folder or a standalone `.js` file, then **Install**. The desktop copies the manifest and its one entry script to `plugins/<id>/` beside the selected daemon config. It never runs the source folder, evaluates a manifest, installs bundled code specially, or downloads dependencies. A standalone `plugins/<id>.js` has that stem as its ID, API 1 and **no permissions**; use a folder to request privileges. Putting a package in the installation folder and choosing **Discover** uses the same loader.

- A new install is disabled. **Enable** runs the entry script once, collects its registrations, resolves local references, then publishes them together. A malformed package is diagnosed by name. Conflicting IDs are excluded; a conflicting shortcut fails activation rather than taking another plugin's key.
- **Disable** unloads the instance. **Reload** explicitly rereads an installed package and constructs a fresh instance; editing its source folder does not edit the installed copy. On restart the desktop rediscovers enabled packages. Separate [single-file mods and window layouts](window-layouts.md) are watched on save. Uncaught event/timer errors stop that instance; the manager shows the error. Command errors are reported to the caller; no operation is retried.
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

Registrations belong to one enabled instance. Commands receive one JSON argument (`null` if absent) and may return JSON. View buttons and shortcuts can target only commands of that same plugin, not shell actions or another plugin. Panels, panes and status providers **publish** their current value with `set`; painting never runs plugin code. UI nodes are native, inert data: `text`, `button`, `row` and `column`. They contain no HTML, file paths, resource loaders, terminal input or browser navigation. A custom pane is a desktop view, not a PTY created behind the daemon's back. A layout registration selects an existing local pane and list of local panels; it is not the on-disk window layout format. Themes affect frame roles, not the terminal's explicit colors or transcript content.

**Call details.** `api.version` is `1`. All functions are synchronous; register commands, shortcuts, subscriptions, timers and providers at top level. Callbacks may change existing panel/pane/status values. Each `register(id,title,…)` ID is local to that capability in that plugin. `keys.bind(chord,command)` accepts one `ctrl-alt-` letter or digit (`w` is reserved); binding a command does not grant a shell action. Command buttons accept optional JSON `args` (default `null`); a shortcut supplies `null`. The trusted command editor accepts a JSON argument, not shell syntax.

A layout takes `{pane: id|null, panels: [id,…]}` (no duplicate panels). `row`/`column` take ordered `children`; a `button` takes `label,command,args?`; `text` takes a string `text`. A tree has at most 256 nodes and 16 levels. The frame color dictionary uses `#rrggbb` and these roles: `canvas`, `strip`, `surface`, `selected`, `edge`, `ink`, `muted`, `focus`, `faint`, `accent`, `teal`, `working`, `attention`, `done`, `blocked`, `error`. Missing roles use the desktop palette; a plugin cannot theme the grant dialog. No markup or network resources are resolved from any presentation value.

**Menus (v1 additive).** `api.menus.register(id,title,commands)` presents an ordered list of 1–128 distinct local command IDs. Selecting an item dispatches that generation's command with `null`. A bad target rejects the registration cut. See the config-root `AGENTS.md` for the function list generated from the same QuickJS `api` object.

## State and authority

`api.events.subscribe(fn)` consumes the daemon's normalized stream. First `subscribed` with `states` (replace), then `agent_event` with `event` (upsert), or `agent_cleared` with `session,pane` (remove). On loss, `disconnected` invalidates the cut; resubscription replaces it, even when empty. See [the actual wire model](../PROTOCOL.md#agent-state-stream). Session and pane IDs and `timestamp_ms` are **decimal strings** here because JavaScript numbers cannot represent every wire u64. There is no replay cursor or synthetic idle transition.

`api.storage.get(key)` returns JSON or `null`; `api.storage.set(key,value)` atomically saves plugin-private JSON outside the installed package. `api.timers.every(milliseconds, fn)` schedules a serial, coalescing callback while enabled, including when no daemon events arrive. Disabling drops all JS state, hooks, timers, registrations and views; storage survives.

`api.network.request({method,url,headers?,body?})` returns `{status,body}` (text). It requires the manifest's `network` permission **and** a separate user grant. No platform HTTP client, socket, import loader, environment, process object, daemon control, browser bridge or filesystem API is exposed to JS. No requests are made by the plugin host on its own.

`api.exec.run(argv, stdin?)` returns `{code,stdout,stderr}`. Exec requires a declaration and a user grant. An arbitrary native program also needs the independent network declaration and grant: once started with the user's OS authority, it can open sockets and access user files. Do not grant both to code you do not trust with that authority. For exec without network, v1 supports audited offline Git invocations: `["git","--version"]` and `["git","hash-object","--stdin"]`; no flags, filenames or environment come from a plugin on this path. The latter hashes the supplied text without writing an object. A generic native child is **not** a portable network sandbox.

HTTP accepts `GET`, `HEAD`, `OPTIONS`, `DELETE`, and `POST`/`PUT`/`PATCH` with an optional UTF-8 body; headers may include an explicit `Authorization` value. No implicit credentials, cookies, environment proxy, redirection or `file:`/Unix-socket transport. HTTP status, including non-2xx, is data; permission, transport and limit failures throw. Requests and responses are capped at 64 KiB of body. Exec takes literal argv and optional UTF-8 stdin (64 KiB); stdout and stderr together are limited to 64 KiB. Offline Git requires system Git. Other programs require a system executable name or an absolute path, not plugin-relative lookup. Revocation stops **future host calls**; it cannot undo a completed external action.

Each QuickJS runtime has a 16 MiB heap limit and 256 KiB stack limit. Turns have a 250 ms JS execution budget and a 3 s total deadline, checked at VM safe points and broker boundaries; this is not a real-time OS guarantee. Up to 128 registrations per instance, including 16 hooks and 16 timers; timer intervals are integers from 1,000 to 2,147,483,647 ms. No promises/jobs. A turn may make at most 256 host calls, 32 of them broker calls. Guest JSON crossing into the host is limited to 256 KiB. The private store permits 128 keys and 256 KiB total, not paths or ambient file I/O.

**Phase 3 integration.** The sidebar's `DaemonClient::watch` publishes coalescible `SessionView` paints. Event hooks do **not** diff those paints: one separate `DaemonClient::subscribe` socket per interested desktop supplies the atomic `states` cut and ordered `AgentChange::{Transition,Cleared}` frames. It closes with the last listener. A newly enabled instance gets the current cut before its first delta. There is no hook for raw PTY, ACP, TSP or mailbox traffic. `SessionGrid` leaves belong to daemon sessions; a plugin-native pane is a client-side surface, not a new wire `PaneMode`. The actual chrome is `Chrome::DARK` with named frame roles, not a Phase 3 plugin theme registry.

Before the daemon client is available there is no cut. A failed subscription can report `disconnected` before the first successful `subscribed`. `network` allows contact with HTTP services reachable by this user, including localhost; it is not an origin allowlist. See the [end-to-end demo and checks](plugin-core-demo.md).

## Team-sync depth check

Build team sync as an optional plugin against an operator-selected service. The service owns authentication and membership enforcement; the desktop gains neither an account system nor an implicit endpoint.

1. **Join / leave.** A command accepts the service URL, workspace and a one-use enrollment code from the user. With a network grant it can exchange that code over HTTPS for a scoped session token. Keep bearer credentials in instance memory and require reauthentication after unload; the JSON store is not an OS keychain. Show membership in a panel; joining or being an admin is a service decision, not a badge asserted by another desktop.
2. **Shared state.** Keep replica identity, membership revision, last acknowledged remote cursor and a bounded outbox together in one plugin-private JSON value. Allocate a local sequence and persist the operation *before* sending. Namespace local daemon IDs by replica, and use `(replica,sequence)` as the idempotency key, never the daemon timestamp. Users can edit shared metadata through commands; presentation uses a pane, panel and status provider. Do not synchronize PTY contents, prompts or tokens via the global agent feed.
3. **Sync in both directions.** Consume the initial cut and upserts/clears. On a fresh cut reconcile the current local replica rather than replaying invented transitions. A timer pulls remote membership and state changes even while local agents are quiet, and drains the outbox using an authorized HTTP request. Persist merged state, acknowledgments and the next cursor together. Retry ambiguous sends with the same key; resolve conflicting writes on the service by revision. A denial or revoked membership stops transmission and is visible locally. No exec permission is needed.

The eight presentation/command/event capabilities alone lack durable local state, user input, an authenticated transport and a wake-up while idle. The JSON store, command argument, explicit HTTP broker (including request headers/body) and lifecycle-owned timer close those gaps. The service, login workflow, conflict policy and team UI are consumers, not core features. No claim of a deployed multi-user system.
