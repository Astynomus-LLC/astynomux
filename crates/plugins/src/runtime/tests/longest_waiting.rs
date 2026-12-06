use super::*;

#[test]
fn focuses_oldest_current_request_not_next_row_or_current_selection() -> Result<()> {
    let dir = TempDir::new()?;
    let mut vm = load(&dir, include_str!("../../../examples/longest-waiting.js"))?;
    let ui = vm.contributions();
    let command = &ui.menus["attention"].commands[0];
    let target = |vm: &mut Instance| vm.invoke(command, &Value::Null).map(|(_, nav)| nav);
    let event = |session: u64, pane: u64, ms: u64, state: &str| {
        json!({"session":session.to_string(), "pane":pane.to_string(),
               "timestamp_ms":ms.to_string(), "state":state})
    };
    let waiting = |s, p, t| event(s, p, t, "waiting_for_input");
    let a = 1_u64 << 54;
    let b = a + 1; // indistinguishable as JS numbers
    vm.event(&json!({"type":"subscribed", "states":[
        waiting(2, 1, b), waiting(b, 2, a), waiting(a, b, a), waiting(a, a, a),
        event(1, 1, 0, "blocked")
    ]}))?;
    for selection in [None, Some((2, Some(1))), Some((a, Some(a)))] {
        vm.selection(selection)?;
        assert_eq!(target(&mut vm)?, Some((a, Some(a))));
    }
    vm.event(&json!({"type":"agent_cleared", "session":a.to_string(), "pane":a.to_string()}))?;
    assert_eq!(target(&mut vm)?, Some((a, Some(b))));
    vm.event(&json!({"type":"agent_event", "event":event(a, b, b, "working")}))?;
    assert_eq!(target(&mut vm)?, Some((b, Some(2))));
    vm.event(&json!({"type":"agent_event", "event":waiting(10, 9, 99)}))?;
    assert_eq!(target(&mut vm)?, Some((10, Some(9))));
    vm.event(&json!({"type":"subscribed", "states":[waiting(8, 7, 100)]}))?;
    assert_eq!(target(&mut vm)?, Some((8, Some(7))));
    vm.event(&json!({"type":"disconnected", "reason":"connection lost"}))?;
    assert_eq!(target(&mut vm)?, None);
    Ok(())
}
