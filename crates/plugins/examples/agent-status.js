// Presentation metadata is a separate daemon cut; only the ordered state hook
// can classify an agent. A stopped pane can retain its last classification.
const key = p => p.session + ":" + p.pane;
const text = text => ({type: "text", text});
const states = new Map();
let roster = null, connected = false, page = 0;
const pageSize = 60; // four nodes per agent, within renderer v1's 256-node budget

api.events.subscribe(frame => {
  if (frame.type === "subscribed") {
    states.clear();
    for (const e of frame.states) states.set(key(e), e.state);
    connected = true;
  } else if (frame.type === "agent_event") {
    states.set(key(frame.event), frame.event.state);
  } else if (frame.type === "agent_cleared") {
    states.delete(key(frame));
  } else if (frame.type === "disconnected") {
    connected = false;
    states.clear();
  }
});
api.events.subscribeRoster(panes => { roster = panes; });
api.commands.register("previous", "Previous board page", () => { page = Math.max(0, page - 1); });
api.commands.register("next", "Next board page", () => { page++; });

api.panes.registerRenderer("board", "Agent status", 1, () => {
  if (!connected || roster === null) return text("Waiting for daemon…");
  const agents = roster.filter(p => p.agent || states.has(key(p)));
  if (!agents.length) { page = 0; return text("No running agents"); }
  const last = Math.ceil(agents.length / pageSize) - 1;
  page = Math.min(page, last);
  const start = page * pageSize;
  const children = agents.slice(start, start + pageSize).map(p => ({
    type: "row", children: [
      text(p.name + " · " + p.pane),
      states.has(key(p)) ? {type: "status_chip", state: states.get(key(p))} : text("State not reported"),
      text(p.model ?? "Model not reported")
    ]
  }));
  if (last > 0) {
    const buttons = [text("Page " + (page + 1) + " of " + (last + 1))];
    if (page > 0) buttons.push({type: "button", label: "Previous", command: "previous"});
    if (page < last) buttons.push({type: "button", label: "Next", command: "next"});
    children.push({type: "row", children: buttons});
  }
  return {type: "list", children};
});
