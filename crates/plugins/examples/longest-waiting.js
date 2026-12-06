// The attention sidebar and this mod read the same daemon observations.
// Only keep panes currently asking for input; a new subscription replaces the cut.
const waiting = new Map();
function update(event) {
  const key = event.session + ":" + event.pane;
  if (event.state === "waiting_for_input") waiting.set(key, event);
  else waiting.delete(key);
}
api.events.subscribe(frame => {
  switch (frame.type) {
    case "subscribed":
      waiting.clear();
      for (const event of frame.states) update(event);
      break;
    case "agent_event": update(frame.event); break;
    case "agent_cleared": update(frame); break;
    case "disconnected": waiting.clear(); break;
  }
});

// IDs and timestamps are unsigned decimal strings. Compare without rounding to Number.
const decimal = (a, b) => a.length - b.length || (a < b ? -1 : a > b ? 1 : 0);
const order = (a, b) => decimal(a.timestamp_ms, b.timestamp_ms) ||
  decimal(a.session, b.session) || decimal(a.pane, b.pane);

api.commands.register("focus", "Focus longest-waiting session", () => {
  let oldest;
  for (const event of waiting.values()) {
    if (!oldest || order(event, oldest) < 0) oldest = event;
  }
  if (oldest) api.workspace.focusSession(oldest.session, oldest.pane);
});
api.menus.register("attention", "Attention", ["focus"]);
