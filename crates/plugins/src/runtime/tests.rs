use super::*;
use serde_json::json;
use tempfile::TempDir;

fn load(dir: &TempDir, source: &str) -> Result<Instance> {
    let broker = Broker::new("test", dir.path(), &Default::default(), &Default::default())?;
    Instance::load(source, broker)
}

#[test]
fn callbacks_cannot_register_or_acquire_ambient_authority() {
    let dir = TempDir::new().unwrap();
    let mut vm = load(&dir, r#"
        api.commands.register("probe", "Probe", () => {
            const denied = f => { try { f(); return false; } catch { return true; } };
            return [api.version, typeof process, typeof require, typeof fetch, typeof Atomics,
                denied(() => api.commands.register("late", "Late", () => 7)),
                denied(() => api.events.subscribe(() => {})),
                denied(() => api.timers.every(1000, () => {})),
                denied(() => api.exec.run(["git", "--version"])),
                denied(() => api.network.request({method: "GET", url: "https://invalid.invalid/"}))];
        });
    "#).unwrap();
    assert_eq!(
        vm.invoke("probe", &Value::Null).unwrap(),
        json!([
            1,
            "undefined",
            "undefined",
            "undefined",
            "undefined",
            true,
            true,
            true,
            true,
            true
        ])
    );
    assert!(vm.invoke("late", &Value::Null).is_err());
    assert!(!vm.has_hooks());
    assert!(vm.next_tick().is_none());
}

#[test]
fn callbacks_publish_snapshots_and_expire_with_the_instance() {
    let dir = TempDir::new().unwrap();
    let mut vm = load(
        &dir,
        r#"
        api.status.register("counter", "Count", "0");
        let count = 0;
        api.events.subscribe(frame => { frame.delta = -10; });
        api.events.subscribe(frame => { count += frame.delta; });
        api.timers.every(1000, () => { api.status.set("counter", String(++count)); });
        api.commands.register("current", "Current", () => count);
    "#,
    )
    .unwrap();
    let old = vm.contributions();
    let gone = Rc::downgrade(&vm.meter);
    vm.event(&json!({"delta": 4})).unwrap();
    let late = vm.next_tick().unwrap() + Duration::from_secs(60);
    vm.tick(late).unwrap();
    vm.tick(late).unwrap();
    assert_eq!(vm.invoke("current", &Value::Null).unwrap(), json!(5));
    assert_eq!(old.status["counter"].text, "0");
    assert_eq!(vm.contributions().status["counter"].text, "5");
    drop(vm);
    assert!(
        gone.upgrade().is_none(),
        "JS roots retained the old runtime"
    );
    let mut replacement = load(&dir, "").unwrap();
    assert!(!replacement.has_hooks());
    assert!(replacement.next_tick().is_none());
    assert!(replacement.contributions().status.is_empty());
    assert!(replacement.invoke("current", &Value::Null).is_err());
}

#[test]
fn reporting_throws_never_invokes_guest_getters_or_formatters() {
    let dir = TempDir::new().unwrap();
    let mut vm = load(&dir, r#"
        let calls = 0;
        api.commands.register("fault", "Fault", () => {
            throw {get message() { ++calls; return "invalid"; }, toString() { ++calls; return "invalid"; }};
        });
        api.commands.register("check", "Check", () => ({calls}));
        Object.getOwnPropertyDescriptor = JSON.parse = JSON.stringify = () => { throw "replaced"; };
    "#).unwrap();
    assert!(
        vm.invoke("fault", &Value::Null)
            .unwrap_err()
            .to_string()
            .contains("plugin threw an exception")
    );
    assert_eq!(
        vm.invoke("check", &Value::Null).unwrap(),
        json!({"calls": 0})
    );
}

#[test]
fn quotas_interrupt_loops_and_cannot_be_reset_by_catching() {
    let dir = TempDir::new().unwrap();
    let error = load(&dir, "for (;;) {}").err().unwrap();
    assert!(error.to_string().contains("deadline"));
    let mut vm = load(
        &dir,
        r#"
        api.commands.register("spin", "Spin", () => { for (;;) {} });
        api.commands.register("read", "Read", () => {
            for (let i = 0; i < 33; ++i) { try { api.storage.get("counter"); } catch {} }
            return 42;
        });
    "#,
    )
    .unwrap();
    assert!(
        vm.invoke("spin", &Value::Null)
            .unwrap_err()
            .to_string()
            .contains("deadline")
    );
    assert!(
        vm.invoke("read", &Value::Null)
            .unwrap_err()
            .to_string()
            .contains("budget")
    );
}

#[test]
fn asynchronous_work_is_not_silently_dropped_or_run_later() {
    let dir = TempDir::new().unwrap();
    for source in ["Promise.resolve(1); 42;", "import('./missing.js'); void 0;"] {
        assert!(
            load(&dir, source)
                .err()
                .unwrap()
                .to_string()
                .contains("asynchronous")
        );
    }
    let mut vm = load(
        &dir,
        r#"
        api.commands.register("async", "Async", async () => 1);
        api.commands.register("thenable", "Thenable", () => ({then() {}}));
    "#,
    )
    .unwrap();
    assert!(
        vm.invoke("thenable", &Value::Null)
            .unwrap_err()
            .to_string()
            .contains("synchronous")
    );
    assert!(
        vm.invoke("async", &Value::Null)
            .unwrap_err()
            .to_string()
            .contains("asynchronous")
    );
}

#[test]
fn heap_and_stack_exhaustion_do_not_take_down_another_instance() {
    let dir = TempDir::new().unwrap();
    let mut limited = load(
        &dir,
        r#"
        api.commands.register("large", "Large", () => "x".repeat(32 << 20).split(""));
        api.commands.register("deep", "Deep", () => {
            function recurse() { return 1 + recurse(); }
            return recurse();
        });
    "#,
    )
    .unwrap();
    let other_dir = TempDir::new().unwrap();
    let mut other = load(
        &other_dir,
        r#"api.commands.register("answer", "Answer", () => 42)"#,
    )
    .unwrap();
    assert!(limited.invoke("large", &Value::Null).is_err());
    assert!(limited.invoke("deep", &Value::Null).is_err());
    assert_eq!(other.invoke("answer", &Value::Null).unwrap(), json!(42));
}

#[test]
fn generated_reference_describes_every_callable_in_a_live_vm() {
    use std::collections::BTreeMap;

    let dir = TempDir::new().unwrap();
    let mut vm = load(
        &dir,
        r#"
        api.commands.register("inspect", "Inspect", () => {
          const entries = {};
          for (const [group, members] of Object.entries(api)) {
            if (typeof members === "function") entries["api." + group] = members.length;
            if (members && typeof members === "object") {
              for (const [name, fn] of Object.entries(members))
                if (typeof fn === "function") entries["api." + group + "." + name] = fn.length;
            }
          }
          return entries;
        });
        "#,
    )
    .unwrap();
    let live: BTreeMap<String, usize> =
        serde_json::from_value(vm.invoke("inspect", &Value::Null).unwrap()).unwrap();
    crate::reference::write_reference(dir.path()).unwrap();
    let reference = std::fs::read_to_string(dir.path().join("AGENTS.md")).unwrap();
    let mut documented = BTreeMap::new();
    for line in reference.lines().filter_map(|s| s.strip_prefix("- `api.")) {
        let (name, tail) = line.split_once('(').unwrap();
        let (params, summary) = tail.split_once(")` — ").unwrap();
        assert!(!summary.is_empty(), "{name}");
        let arity = params
            .split(',')
            .filter(|param| !param.trim().is_empty())
            .count();
        assert!(documented.insert(format!("api.{name}"), arity).is_none());
    }
    assert_eq!(documented, live);
}

#[test]
fn menus_resolve_local_forward_references_and_preserve_display_order() {
    let dir = TempDir::new().unwrap();
    let mut vm = load(
        &dir,
        r#"
        api.menus.register("tools", "Tools", ["second", "first"]);
        api.commands.register("first", "First", () => 1);
        api.commands.register("second", "Second", () => 2);
        "#,
    )
    .unwrap();
    let cut = vm.contributions();
    let menu = &cut.menus["tools"];
    assert_eq!(menu.title, "Tools");
    assert_eq!(menu.commands, ["second", "first"]);
    assert_eq!(
        vm.invoke(&menu.commands[0], &Value::Null).unwrap(),
        json!(2)
    );
}

#[test]
fn menus_reject_invalid_targets_before_activation() {
    let dir = TempDir::new().unwrap();
    for (commands, expected) in [
        ("[]", "array of 1 to"),
        ("Array(129).fill('local')", "array of 1 to"),
        ("['local', 'local']", "duplicate local menu command"),
        ("['mod:other.local']", "local menu command"),
        ("['other.local']", "local menu command"),
        ("['close-window']", "local menu command"),
    ] {
        let source = format!(
            "api.commands.register('local', 'Local', () => null);\n\
             api.menus.register('tools', 'Tools', {commands});"
        );
        let error = load(&dir, &source).err().unwrap().to_string();
        assert!(error.contains(expected), "{commands}: {error}");
    }
}

#[test]
fn renderer_faults_replace_only_the_faulting_pane_and_recover() -> Result<()> {
    let dir = TempDir::new()?;
    let mut vm = load(
        &dir,
        r#"
        let mode = "throw", staleJobRan = false;
        api.events.subscribe(frame => { mode = frame.mode; });
        api.panes.registerRenderer("board", "Board", 1, () => {
          const chip = {type: "status_chip", state: "working"};
          let last = chip;
          switch (mode) {
            case "throw": throw Error("board\nfault");
            case "timeout": while (true) {}
            case "malformed": last = {type: "status_chip", state: "idle"}; break;
            case "wrong-shape": last = {type: "status_chip", state: {done: null}}; break;
            case "tuple": last = ["text", "not a node"]; break;
            case "forged": last = {type: "render_error", message: "not from the host"}; break;
            case "extra": last = {type: "text", text: "ok", href: "bad"}; break;
            case "missing-command": last = {type: "button", label: "Run", command: "missing"}; break;
            case "too-large": return {type: "list", children: Array(256).fill(chip)};
            case "async": Promise.resolve().then(() => { staleJobRan = true }); break;
            case "host-call": api.status.set("stable", "leaked"); break;
          }
          if (staleJobRan) throw Error("a quarantined job ran");
          return {type: "list", children: [{type: "text", text: "first"}, last]};
        });
        api.panes.registerRenderer("sibling", "Sibling", 1, () => ({type: "text", text: mode}));
        api.status.register("stable", "Stable", "unchanged");
        "#,
    )?;
    let initial = vm.contributions();
    assert!(
        matches!(&initial.panes["board"].view, View::RenderError { message } if message.contains("board fault"))
    );
    for (mode, diagnostic) in [
        ("timeout", "deadline"),
        ("malformed", "idle"),
        ("wrong-shape", "state string"),
        ("tuple", "View object"),
        ("forged", "render_error"),
        ("extra", "href"),
        ("missing-command", "missing"),
        ("too-large", "256 nodes"),
        ("async", "asynchronous"),
        ("host-call", "host calls"),
    ] {
        vm.event(&json!({"mode": mode}))?;
        let cut = vm.contributions();
        assert!(
            matches!(&cut.panes["board"].view, View::RenderError { message } if message.contains(diagnostic)),
            "{mode}: {:?}",
            cut.panes["board"].view
        );
        assert!(matches!(&cut.panes["sibling"].view, View::Text {text} if text == mode));
        assert_eq!(cut.status["stable"].text, "unchanged");
    }
    vm.event(&json!({"mode": "healthy"}))?;
    let cut = vm.contributions();
    assert!(matches!(&cut.panes["board"].view, View::List { children }
        if matches!(children.as_slice(), [View::Text { .. }, View::StatusChip { state: astynomux_client::AgentState::Working }])));
    assert!(matches!(&initial.panes["sibling"].view, View::Text {text} if text == "throw"));
    Ok(())
}

#[test]
fn unsupported_renderer_tree_versions_are_rejected_at_registration() -> Result<()> {
    let dir = TempDir::new()?;
    for version in ["2", "'1'", "null"] {
        let source = format!(
            "api.panes.registerRenderer('board', 'Board', {version}, () => ({{type:'text', text:'wrong contract'}}))"
        );
        let error = load(&dir, &source).err().unwrap();
        assert!(error.to_string().contains("renderer tree version"));
    }
    Ok(())
}

#[test]
fn successful_command_and_timer_callbacks_refresh_the_renderer() -> Result<()> {
    let dir = TempDir::new()?;
    let mut vm = load(
        &dir,
        r#"
        let phase = "initial";
        api.panes.registerRenderer("board", "Board", 1, () => ({type: "text", text: phase}));
        api.commands.register("advance", "Advance", () => { phase = "clicked" });
        api.timers.every(1000, () => { phase = "ticked" });
        "#,
    )?;
    vm.invoke("advance", &Value::Null)?;
    let clicked = vm.contributions();
    vm.tick(vm.next_tick().unwrap())?;
    assert!(matches!(&clicked.panes["board"].view, View::Text { text } if text == "clicked"));
    assert!(
        matches!(&vm.contributions().panes["board"].view, View::Text { text } if text == "ticked")
    );
    Ok(())
}
