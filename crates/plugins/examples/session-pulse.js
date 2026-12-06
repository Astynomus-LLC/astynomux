// Agent data comes only from the daemon subscription. Window selection is a local cursor.
const text = text => ({type: "text", text});
const states = new Map();  // session -> pane -> latest observation
const waiting = new Map(); // session -> set of waiting panes; count sessions, navigate panes
let session = null, pane = null, online = false;

// Daemon IDs and timestamps are unsigned decimal strings, not JS numbers.
const compare = (a, b) => a.length - b.length || (a < b ? -1 : a > b ? 1 : 0);
function update(s, p, event) {
  if (event) {
    if (!states.has(s)) states.set(s, new Map());
    states.get(s).set(p, event);
  } else if (states.has(s)) {
    states.get(s).delete(p);
    if (!states.get(s).size) states.delete(s);
  }
  if (event?.state === "waiting_for_input") {
    if (!waiting.has(s)) waiting.set(s, new Set());
    waiting.get(s).add(p);
  } else if (waiting.has(s)) {
    waiting.get(s).delete(p);
    if (!waiting.get(s).size) waiting.delete(s);
  }
}

function activityTime(ms) {
  const n = Number(ms);
  if (!Number.isSafeInteger(n)) return ms + " ms since epoch";
  const pad = n => String(n).padStart(2, "0");
  return [Math.floor(n / 3600000) % 24, Math.floor(n / 60000) % 60,
    Math.floor(n / 1000) % 60].map(pad).join(":") + " UTC";
}
function panel() {
  if (!online) return text("Waiting for daemon…");
  if (session === null) return text("No session selected");
  let last = null;
  for (const e of states.get(session)?.values() ?? []) {
    if (!last || compare(e.timestamp_ms, last.timestamp_ms) >= 0) last = e;
  }
  if (!last) return text("Session " + session + " · No activity reported");
  return {type: "column", children: [
    text("Session " + session + " · Pane " + last.pane),
    {type: "status_chip", state: last.state},
    text("Last activity · " + activityTime(last.timestamp_ms)),
    ...(last.detail ? [text(last.detail)] : [])
  ]};
}

api.panels.register("activity", "Session pulse", panel());
api.status.register("waiting", "Waiting", "—");
api.workspace.subscribeSelection((s, p) => {
  const changed = session !== s;
  session = s;
  pane = p;
  if (changed) api.panels.set("activity", panel());
});
api.events.subscribe(f => {
  const oldCount = waiting.size, wasOnline = online;
  let refresh = true;
  if (f.type === "subscribed" || f.type === "disconnected") {
    states.clear();
    waiting.clear();
    online = f.type === "subscribed";
    if (online) for (const e of f.states) update(e.session, e.pane, e);
  } else if (f.type === "agent_event" || f.type === "agent_cleared") {
    const e = f.event ?? f;
    update(e.session, e.pane, f.event);
    refresh = e.session === session;
  } else return;
  if (refresh) api.panels.set("activity", panel());
  if (oldCount !== waiting.size || wasOnline !== online)
    api.status.set("waiting", online ? String(waiting.size) : "—");
});

api.commands.register("next-waiting", "Jump to next waiting agent", () => {
  // Find the successor in numeric (session,pane) order, wrapping once.
  let first, next;
  const before = (s, p, pair) => !pair || compare(s, pair[0]) < 0 ||
    (s === pair[0] && compare(p, pair[1]) < 0);
  for (const [s, panes] of waiting) for (const p of panes) {
    if (before(s, p, first)) first = [s, p];
    const after = session === null || compare(s, session) > 0 ||
      (s === session && (pane === null || compare(p, pane) > 0));
    if (after && before(s, p, next)) next = [s, p];
  }
  const target = next ?? first;
  if (target) api.workspace.focusSession(target[0], target[1]);
});
api.keys.bind("ctrl-alt-j", "next-waiting");
