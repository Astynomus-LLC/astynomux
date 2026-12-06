// Called once, in a pristine context. The two Rust functions remain lexical; neither
// a native dispatcher nor a guest-writable callback table is installed on globalThis.
(change, broker, version, reference) => {
  "use strict";
  const {freeze, defineProperty, getOwnPropertyDescriptor, hasOwn} = Object;
  const {stringify, parse} = JSON;
  const {isFinite} = Number;
  const Fail = TypeError;
  const slice = Function.call.bind(String.prototype.slice);
  // No job queue is ever serviced. Remove the one non-Promise way to enqueue
  // arbitrary work; the runtime catches all Promise creation, including import().
  delete globalThis.queueMicrotask;

  function encode(value) {
    return stringify(value, (_, v) => {
      switch (typeof v) {
        case "string": case "boolean": case "object": return v;
        case "number": if (isFinite(v)) return v;
      }
      throw new Fail("expected JSON data");
    });
  }
  function checkFunction(fn) {
    if (typeof fn !== "function") throw new Fail("expected a callback function");
  }
  function sync(value) {
    if (value != null && (typeof value === "object" || typeof value === "function") &&
        typeof value.then === "function") throw new Fail("plugin callbacks must be synchronous");
    return value;
  }
  // Only reference generation keeps a side table. Its keys are the served
  // functions themselves; no metadata, dispatchers or callback roots escape.
  const docs = reference ? new Map() : null;
  function method(params, summary, fn, permission) {
    if (docs) docs.set(fn, {params, summary, permission});
    return fn;
  }
  const register = (kind, param, summary) => method("id, title, " + param, summary,
    (id, title, value) => change(kind, id, title, encode(value), null));
  const surface = (kind, param, summary) => freeze({
    register: register(kind, param, summary),
    set: method("id, " + param, "Replace this instance's registered " + kind + " value.",
      (id, value) => change(kind + ".set", id, "", encode(value), null))
  });
  const api = freeze({
    version,
    commands: freeze({register: method("id, title, fn",
      "Register a local command. `fn(args)` receives JSON (null if absent); return JSON or undefined (null).",
      (id, title, fn) => {
        checkFunction(fn);
        change("command", id, title, "null", arg => {
          const value = sync(fn(arg));
          return value === undefined ? "null" : encode(value);
        });
      })}),
    keys: freeze({bind: method("chord, command",
      "Bind a local command with null args. Use `ctrl-alt-` plus one lowercase letter or digit, except reserved w.",
      (chord, command) => change("key", chord, command, "", null))}),
    menus: freeze({register: register("menu", "commands",
      "Show an ordered array of 1–128 distinct local command IDs. A selection invokes that command with null args.")}),
    panels: surface("panel", "view", "Register a titled panel from a View tree."),
    panes: freeze({
      ...surface("pane", "view", "Register a native desktop pane from a View tree, not a daemon PTY."),
      registerRenderer: method("id, title, treeVersion, fn",
        "Declare a pane drawn from the View tree returned by `fn()`; pass the number `1` for treeVersion.",
        (id, title, treeVersion, fn) => {
          if (treeVersion !== 1) throw new Fail("unsupported renderer tree version (expected 1)");
          checkFunction(fn);
          change("renderer", id, title, "", () => encode(sync(fn())));
        })
    }),
    status: surface("status", "text", "Register single-line status text (at most 512 UTF-8 bytes, no controls)."),
    themes: freeze({register: register("theme", "colors",
      "Map frame roles (listed below) to `#rrggbb` strings. Missing roles keep their default colors.")}),
    layouts: freeze({register: register("layout", "layout",
      "Select local surfaces with `{pane: id|null, panels: [id, …]}`; no duplicate panels. This is not the window layout file format.")}),
    workspace: freeze({
      subscribeSelection: method("fn",
        "Receive the current local window selection in `fn(session, pane)` on activation, changes and reload. IDs are decimal strings, or null for no session / unresolved pane. Pending selection changes may coalesce between commands.",
        fn => {
          checkFunction(fn);
          change("selection", "", "", "", ([session, pane]) => { sync(fn(session, pane)); });
        }),
      focusSession: method("session, pane?",
        "Request navigation to an existing session, optionally focusing a specific pane. Pass decimal string IDs. Only during a user-invoked command; its last request takes effect if the command succeeds and the target still exists.",
        (session, pane) => {
          if (typeof session !== "string" || (pane !== undefined && (typeof pane !== "string" || !pane.length)))
            throw new Fail("expected decimal string IDs");
          change("focus", session, pane === undefined ? "" : pane, "", null);
        })
    }),
    events: freeze({
      subscribe: method("fn", "Receive normalized state frames in `fn(frame)`; see the state reducer below.", fn => {
        checkFunction(fn);
        change("event", "", "", "", frame => { sync(fn(frame)); });
      }),
      subscribeRoster: method("fn",
        "Receive replacement arrays of running `{session, pane, name, agent, model}` records. IDs are decimal strings; name is the session name. `agent` is true for an ACP primary, bound native adapter, active foreground harness or visible negotiated TSP surface (not a TSP offer). It does not imply a state. `model` is the confirmed ACP ID or visible TSP model name, otherwise null. An unavailable roster is cleared. Join with normalized events by both IDs.",
        fn => {
          checkFunction(fn);
          change("roster", "", "", "", rows => { sync(fn(rows)); });
        })
    }),
    timers: freeze({every: method("ms, fn",
      "Call `fn()` serially while enabled. Missed ticks coalesce. Interval: integer 1000–2147483647 ms.", (ms, fn) => {
        checkFunction(fn);
        change("timer", "", "", encode(ms), () => { sync(fn()); });
      })}),
    storage: freeze({
      get: method("key", "Read instance-private persistent JSON; returns null if absent.",
        key => parse(broker("storage.get", encode(key)))),
      set: method("key, value", "Atomically save JSON under a private key. Storage survives disable/reload.",
        (key, value) => { broker("storage.set", encode({__proto__: null, key, value})); })
    }),
    network: freeze({request: method("spec",
      "Requires network. Pass `{method, url, headers?, body?}`; returns `{status, body}` (text), including non-2xx responses.",
      spec => parse(broker("network.request", encode(spec))), "network")}),
    exec: freeze({run: method("argv, stdin?",
      "Requires exec; arbitrary programs also require network. Pass literal argv and optional UTF-8 input. Returns `{code, stdout, stderr}`.",
      (argv, stdin) => {
        const input = {__proto__: null, argv};
        if (stdin !== undefined) input.stdin = stdin;
        return parse(broker("exec.run", encode(input)));
      }, "exec")})
  });
  if (docs) {
    const lines = [];
    for (const [group, members] of Object.entries(api)) {
      if (group === "version") continue;
      for (const [name, fn] of Object.entries(members)) {
        const {params, summary, permission} = docs.get(fn);
        lines.push("- `api." + group + "." + name + "(" + params + ")` — " +
          (permission ? "[permission: " + permission + "] " : "") + summary);
      }
    }
    return lines.join("\n");
  }

  // The host moves this temporary property into an immutable global lexical
  // binding before loading any guest. Reflecting over globals cannot recover it.
  defineProperty(globalThis, "api", {value: api, configurable: true});
  // Only host-supplied source is validated. Revoking *all* intrinsic dynamic
  // code constructors also closes computed/reflected routes to unvalidated code.
  for (const fn of [function(){}, function*(){}, async function(){}, async function*(){}])
    delete Object.getPrototypeOf(fn).constructor;
  delete globalThis.Function;
  delete globalThis.eval;

  // Never inspect thrown values via coercion, stack formatting or a property getter.
  // Proxy is deliberately not an installed intrinsic, so own-descriptor lookup is inert.
  return thrown => {
    if (typeof thrown === "string") return "\0" + slice(thrown, 0, 256);
    if (thrown !== null && typeof thrown === "object") {
      const d = getOwnPropertyDescriptor(thrown, "message");
      const stack = getOwnPropertyDescriptor(thrown, "stack");
      const trace = stack && hasOwn(stack, "value") && typeof stack.value === "string" ? slice(stack.value, 0, 2048) : "";
      if (d && hasOwn(d, "value") && typeof d.value === "string") return trace + "\0" + slice(d.value, 0, 256);
    }
    return "plugin threw an exception";
  };
}
