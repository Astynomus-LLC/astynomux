use super::*;
use anyhow::Result;
use astynomux_client::{AgentChange, AgentEvent, AgentState, Confidence};
use serde_json::json;
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    thread,
};
use tempfile::TempDir;

struct Case {
    _dir: TempDir,
    config: PathBuf,
    host: Host,
}

impl Case {
    fn new() -> Result<Self> {
        let dir = tempfile::tempdir()?;
        let config = dir.path().join("config");
        Ok(Self {
            host: Host::open(&config, None)?,
            config,
            _dir: dir,
        })
    }

    fn install(&mut self, id: &str, source: &str, permissions: &[&str]) -> Result<String> {
        let folder = self._dir.path().join(id);
        fs::create_dir(&folder)?;
        fs::write(
            folder.join("manifest.json"),
            serde_json::to_vec(&json!({
                "api_version":1,"id":id,"name":id,"entry":"main.js","permissions":permissions
            }))?,
        )?;
        fs::write(folder.join("main.js"), source)?;
        Ok(self.host.apply(Action::Install(folder))?.0)
    }

    fn call(&mut self, id: &str, cmd: &str, args: Value) -> Result<Value> {
        let generation = self.host.entry(id)?.generation;
        let (message, _) = self.host.apply(Action::Invoke {
            id: id.into(),
            generation,
            command: cmd.into(),
            args,
        })?;
        Ok(serde_json::from_str(
            message.strip_prefix(&format!("{id}.{cmd}: ")).unwrap(),
        )?)
    }

    fn shortcut(&mut self, id: &str, command: &str, shortcut: Shortcut) -> Result<String> {
        self.host
            .apply(Action::SetShortcut {
                id: id.into(),
                generation: self.host.entry(id)?.generation,
                command: command.into(),
                shortcut,
            })
            .map(|(message, _)| message)
    }

    fn grant(&mut self, id: &str, permission: Permission, allow: bool) -> Result<String> {
        self.host
            .apply(Action::Grant {
                id: id.into(),
                generation: self.host.entry(id)?.generation,
                permission,
                allow,
            })
            .map(|(message, _)| message)
    }
}

fn observed(session: u64, pane: u64, state: AgentState) -> Arc<AgentEvent> {
    Arc::new(AgentEvent {
        session,
        pane,
        previous: None,
        state,
        timestamp_ms: u64::MAX,
        source: "test-adapter".into(),
        confidence: Confidence::High,
        detail: None,
    })
}

#[test]
fn documented_consumer_installs_calls_unloads_and_reloads() -> Result<()> {
    // Exercise the actual author example as a guest, not a special bundled plugin.
    let docs = include_str!("../../../docs/plugin-api-v1.md");
    let source = docs
        .split_once("```js\n")
        .unwrap()
        .1
        .split_once("\n```")
        .unwrap()
        .0;
    let mut case = Case::new()?;
    println!("{}", case.install("desk", source, &[])?);
    assert!(case.call("desk", "count", Value::Null).is_err());
    println!("{}", case.host.apply(Action::Enable("desk".into()))?.0);
    let info = &case.host.snapshot().plugins["desk"];
    let first = info.generation;
    assert!(info.loaded && info.grants.is_empty());
    let command = info.ui.keys["ctrl-alt-k"].clone();
    assert_eq!(info.ui.themes["violet"].colors["accent"], "#bd9cff");
    let layout = &info.ui.layouts["desk"];
    assert_eq!(layout.pane.as_deref(), Some("desk"));
    assert_eq!(layout.panels, ["summary"]);
    let View::Column { children } = &info.ui.panes["desk"].view else {
        panic!("missing native column")
    };
    assert!(matches!(&children[1], View::Button {command, ..} if command == "count"));
    assert_eq!(case.call("desk", &command, Value::Null)?, 1);
    let paint = case.host.snapshot();
    let ui = &paint.plugins["desk"].ui;
    assert!(matches!(&ui.panels["summary"].view, View::Text {text} if text == "1"));
    println!(
        "key -> {command}; panel and status = {}",
        ui.status["counter"].text
    );
    assert_eq!(ui.status["counter"].text, "1");
    case.host.notify(Frame::Snapshot(vec![]));
    case.host
        .notify(Frame::Change(AgentChange::Transition(observed(
            1,
            2,
            AgentState::Blocked,
        ))));
    let active = case.host.snapshot();
    assert!(
        matches!(&active.plugins["desk"].ui.panes["desk"].view, View::Row{children} if matches!(&children[0], View::Text{text} if text == "blocked"))
    );
    println!("{}", case.host.apply(Action::Disable("desk".into()))?.0);
    assert_eq!(
        case.host.snapshot().plugins["desk"].ui.as_ref(),
        &Contributions::default()
    );
    assert!(!case.host.has_hooks());
    assert!(case.call("desk", &command, Value::Null).is_err());
    case.host.apply(Action::Enable("desk".into()))?;
    println!("{}", case.host.apply(Action::Reload("desk".into()))?.0);
    assert!(
        case.host
            .apply(Action::Invoke {
                id: "desk".into(),
                generation: first,
                command: command.clone(),
                args: Value::Null
            })
            .is_err()
    );
    assert_eq!(case.call("desk", &command, Value::Null)?, 2);
    println!("fresh instance, durable count = 2; stale control refused");
    let config = case.config.clone();
    drop(case.host);
    let reopened = Host::open(&config, None)?;
    assert_eq!(
        reopened.snapshot().plugins["desk"].ui.status["counter"].text,
        "2"
    );
    Ok(())
}

#[test]
fn undeclared_and_ungranted_calls_are_refused_even_from_commands() -> Result<()> {
    let source = r#"
        api.commands.register('process','Process', () => api.exec.run(['git','--version']));
        api.commands.register('request','Request', url => api.network.request({method:'GET',url}));
    "#;
    let listener = TcpListener::bind("127.0.0.1:0")?;
    listener.set_nonblocking(true)?;
    let url = json!(format!("http://{}/", listener.local_addr()?));
    let mut case = Case::new()?;
    for (id, declarations) in [("none", vec![]), ("declared", vec!["exec", "network"])] {
        case.install(id, source, &declarations)?;
        if declarations.is_empty() {
            let error = format!(
                "{:#}",
                case.host.apply(Action::Enable(id.into())).unwrap_err()
            );
            assert!(
                error.contains("exec") && error.contains("network"),
                "{error}"
            );
            assert!(!case.host.snapshot().plugins[id].loaded);
            continue;
        }
        case.host.apply(Action::Enable(id.into()))?;
        for (command, arg, permission) in [
            ("process", Value::Null, "exec"),
            ("request", url.clone(), "network"),
        ] {
            let error = format!("{:#}", case.call(id, command, arg).unwrap_err());
            println!("{error}");
            assert!(error.contains(&format!(
                "{permission} permission must be declared and granted"
            )));
        }
    }
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    assert!(case.grant("none", Permission::Exec, true).is_err());
    case.grant("declared", Permission::Exec, true)?;
    let child = case.call("declared", "process", Value::Null)?;
    assert_eq!(child["code"], 0);
    assert!(
        child["stdout"]
            .as_str()
            .unwrap()
            .starts_with("git version ")
    );
    case.grant("declared", Permission::Exec, false)?;
    assert!(case.call("declared", "process", Value::Null).is_err());
    assert!(case.call("declared", "request", url).is_err());
    Ok(())
}

#[test]
fn changed_code_cannot_inherit_pending_or_previously_approved_grants() -> Result<()> {
    let mut case = Case::new()?;
    let source =
        "api.commands.register('version','Version',()=>api.exec.run(['git','--version']));";
    case.install("reader", source, &["exec"])?;
    case.host.apply(Action::Enable("reader".into()))?;
    case.grant("reader", Permission::Exec, true)?;
    let old = case.host.entries["reader"].generation;
    fs::write(
        case.config.join("plugins/reader/main.js"),
        format!("// edited\n{source}"),
    )?;
    let error = case
        .host
        .apply(Action::Grant {
            id: "reader".into(),
            generation: old,
            permission: Permission::Exec,
            allow: true,
        })
        .unwrap_err();
    assert!(error.to_string().contains("review"));
    assert!(case.host.snapshot().plugins["reader"].grants.is_empty());
    assert!(
        format!(
            "{:#}",
            case.call("reader", "version", Value::Null).unwrap_err()
        )
        .contains("declared and granted")
    );
    Ok(())
}

#[test]
fn exact_cut_replaces_stale_events_and_is_delivered_to_late_listeners() -> Result<()> {
    let mut case = Case::new()?;
    let source = "let frames=[]; api.events.subscribe(f=>frames.push(f)); api.commands.register('seen','Seen',()=>frames);";
    let path = case._dir.path().join("reader.js");
    fs::write(&path, source)?;
    case.host.apply(Action::Install(path))?;
    case.host.apply(Action::Enable("reader".into()))?;
    let current = observed(u64::MAX, 9007199254740993, AgentState::Working);
    case.host.notify(Frame::Snapshot(vec![current.clone()]));
    case.host.notify(Frame::Change(AgentChange::Cleared {
        session: current.session,
        pane: current.pane,
    }));
    case.host.notify(Frame::Disconnected("lagged".into()));
    case.host.notify(Frame::Snapshot(vec![]));
    let frames = case.call("reader", "seen", Value::Null)?;
    let first = &frames[0]["states"][0];
    assert_eq!(first["timestamp_ms"], u64::MAX.to_string());
    assert_eq!(first["session"], u64::MAX.to_string());
    assert_eq!(first["pane"], "9007199254740993");
    assert_eq!(
        frames[1],
        json!({"type":"agent_cleared","session":u64::MAX.to_string(),"pane":"9007199254740993"})
    );
    assert_eq!(frames[2]["type"], "disconnected");
    assert_eq!(frames[3], json!({"type":"subscribed","states":[]}));
    case.host.apply(Action::Reload("reader".into()))?;
    assert_eq!(
        case.call("reader", "seen", Value::Null)?,
        json!([{"type":"subscribed","states":[]}])
    );
    Ok(())
}

#[test]
fn roster_hooks_receive_exact_replacements_and_do_not_subscribe_to_classification() -> Result<()> {
    let mut case = Case::new()?;
    case.install(
        "inventory",
        r#"
        let rows = [], calls = 0;
        api.events.subscribeRoster(r => { rows = r; calls++; });
        api.commands.register("seen", "Seen", () => ({rows, calls}));
    "#,
        &[],
    )?;
    case.host.apply(Action::Enable("inventory".into()))?;
    assert!(!case.host.has_hooks());
    case.host
        .notify(Frame::Snapshot(vec![observed(7, 8, AgentState::Done)]));
    let mut pane = RunningPane {
        session: u64::MAX,
        pane: 9007199254740993,
        name: "survey".into(),
        agent: true,
        model: None,
    };
    let mut row = json!({"session":u64::MAX.to_string(),"pane":"9007199254740993","name":"survey","agent":true,"model":null});
    case.host.notify_roster(vec![pane.clone()]);
    case.host.notify_roster(vec![pane.clone()]);
    assert_eq!(
        case.call("inventory", "seen", Value::Null)?,
        json!({"rows":[row],"calls":1})
    );
    pane.model = Some("atlas/v2".into());
    row["model"] = json!("atlas/v2");
    case.host.notify_roster(vec![pane]);
    assert_eq!(
        case.call("inventory", "seen", Value::Null)?,
        json!({"rows":[row],"calls":2})
    );
    case.host.apply(Action::Reload("inventory".into()))?;
    assert_eq!(
        case.call("inventory", "seen", Value::Null)?,
        json!({"rows":[row],"calls":1})
    );
    case.host.notify_roster(vec![]);
    assert_eq!(
        case.call("inventory", "seen", Value::Null)?,
        json!({"rows":[],"calls":2})
    );
    case.host.apply(Action::Disable("inventory".into()))?;
    assert!(!case.host.has_roster_hooks());
    Ok(())
}

#[test]
fn workspace_selection_reseeds_on_reload_without_replaying_transitions() -> Result<()> {
    let mut case = Case::new()?;
    case.install(
        "reader",
        r#"
        const seen = [];
        api.workspace.subscribeSelection((s,p) => seen.push([s,p]));
        api.commands.register("seen", "Seen", () => seen);
        "#,
        &[],
    )?;
    case.host.apply(Action::Enable("reader".into()))?;
    let session = u64::MAX;
    for pane in [None, Some(5), Some(5), Some(9)] {
        case.host.select(Some((session, pane)));
    }
    let id = session.to_string();
    assert_eq!(
        case.call("reader", "seen", Value::Null)?,
        json!([[null, null], [id, null], [id, "5"], [id, "9"]])
    );
    case.host.apply(Action::Reload("reader".into()))?;
    case.host.select(None);
    assert_eq!(
        case.call("reader", "seen", Value::Null)?,
        json!([[id, "9"], [null, null]])
    );
    Ok(())
}

#[tokio::test]
async fn workspace_commands_survive_coalesced_paint_without_replay() -> Result<()> {
    let dir = TempDir::new()?;
    let script = dir.path().join("jump.js");
    fs::write(
        &script,
        r#"
        let selected;
        api.workspace.subscribeSelection((s,p) => selected = p === null ? [s] : [s,p]);
        api.commands.register("go", "Jump", () => api.workspace.focusSession(...selected));
        api.commands.register("fail", "Fail", () => { api.workspace.focusSession("99"); throw "no"; });
        api.commands.register("finished", "Finished", () => "done");
        "#,
    )?;
    let (mut plugins, mut updates) =
        DesktopPlugins::start(dir.path().join("config"), tokio::runtime::Handle::current());
    plugins.send(Action::Install(script))?;
    plugins.send(Action::Enable("jump".into()))?;
    let deadline = std::time::Duration::from_secs(5);
    let generation = tokio::time::timeout(
        deadline,
        updates.wait_for(|s| s.plugins.get("jump").is_some_and(|p| p.loaded)),
    )
    .await??
    .plugins["jump"]
        .generation;
    let command = |name: &str| Action::Invoke {
        id: "jump".into(),
        generation,
        command: name.into(),
        args: Value::Null,
    };
    for pane in 1..=7 {
        plugins.select(Some((u64::MAX, Some(pane))));
    }
    plugins.send(command("go"))?;
    for session in 1..=3 {
        plugins.select(Some((session, None)));
    }
    plugins.send(command("go"))?;
    plugins.send(command("fail"))?;
    plugins.send(command("finished"))?;
    tokio::time::timeout(
        deadline,
        updates.wait_for(|s| s.feedback.as_deref() == Some("jump.finished: \"done\"")),
    )
    .await??;
    for (session, pane) in [(u64::MAX, Some(7)), (3, None)] {
        assert_eq!(
            plugins.next_navigation(),
            Some(Navigation {
                id: "jump".into(),
                generation,
                session,
                pane
            })
        );
    }
    assert_eq!(plugins.next_navigation(), None);

    // A delayed click on the retired generation cannot retarget the new VM.
    plugins.send(Action::Reload("jump".into()))?;
    plugins.send(command("go"))?;
    tokio::time::timeout(
        deadline,
        updates.wait_for(|s| {
            s.feedback
                .as_deref()
                .is_some_and(|m| m.contains("not dispatched"))
        }),
    )
    .await??;
    assert_eq!(plugins.next_navigation(), None);
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn releasing_last_roster_hook_cancels_the_in_flight_control_socket() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader as AsyncReader};
    // A pending list is a deterministic barrier: no need to sleep through a poll.
    let dir = tempfile::Builder::new()
        .prefix("ax-")
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in("/tmp")?;
    let path = dir.path().join("s");
    let daemon = tokio::net::UnixListener::bind(&path)?;
    let script = dir.path().join("inventory.js");
    fs::write(&script, "api.events.subscribeRoster(() => {});")?;
    let (plugins, _snapshots) = DesktopPlugins::start(
        dir.path().join("settings"),
        tokio::runtime::Handle::current(),
    );
    plugins.connect(astynomux_client::DaemonClient::new(path));
    plugins.send(Action::Install(script))?;
    plugins.send(Action::Enable("inventory".into()))?;
    let mut socket = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        let mut socket = AsyncReader::new(daemon.accept().await?.0);
        let mut request = String::new();
        socket.read_line(&mut request).await?;
        assert_eq!(serde_json::from_str::<Value>(&request)?["type"], "list");
        Ok::<_, anyhow::Error>(socket)
    })
    .await??;
    plugins.send(Action::Disable("inventory".into()))?;
    // Shorter than the control timeout: the connection was actively released.
    assert_eq!(
        tokio::time::timeout(std::time::Duration::from_secs(1), socket.read(&mut [0])).await??,
        0
    );
    Ok(())
}

#[test]
fn broken_or_conflicting_contributions_cannot_dispatch_foreign_commands() -> Result<()> {
    let mut case = Case::new()?;
    case.install(
        "one",
        "api.commands.register('go','Go',()=>42);api.keys.bind('ctrl-alt-g','go');",
        &[],
    )?;
    case.host.apply(Action::Enable("one".into()))?;
    for (id, source) in [
        (
            "two",
            "api.commands.register('mine','Mine',()=>0);api.keys.bind('ctrl-alt-g','mine');",
        ),
        (
            "foreign",
            "api.panes.register('show','Show',{type:'button',label:'Go',command:'go'});",
        ),
        (
            "link",
            "api.panels.register('url','URL',{type:'image',url:'https://invalid.invalid'});",
        ),
        (
            "broken",
            "api.commands.register('no','No',()=>0);throw Error('init failed');",
        ),
        (
            "invalid",
            "api.layouts.register('bad','Bad',{pane:'missing',panels:[]});",
        ),
    ] {
        case.install(id, source, &[])?;
        assert!(case.host.apply(Action::Enable(id.into())).is_err());
        let snapshot = case.host.snapshot();
        assert!(snapshot.plugins[id].error.is_some());
        assert!(!snapshot.plugins[id].loaded);
        assert_eq!(snapshot.plugins[id].ui.as_ref(), &Contributions::default());
    }
    assert_eq!(case.call("one", "go", Value::Null)?, 42);
    Ok(())
}

#[test]
fn user_shortcuts_survive_edits_and_refused_changes_without_restarting_the_vm() -> Result<()> {
    let mut case = Case::new()?;
    let script = "
        let n = 0;
        api.commands.register('count', 'Count', () => ++n);
        api.commands.register('stop', 'Stop', () => 0);
        api.keys.bind('ctrl-alt-k', 'count');
        api.keys.bind('ctrl-alt-1', 'count');
        api.keys.bind('ctrl-alt-s', 'stop');
    ";
    case.install("desk", script, &[])?;
    case.host.apply(Action::Enable("desk".into()))?;
    assert_eq!(case.call("desk", "count", Value::Null)?, 1);
    case.shortcut("desk", "count", Shortcut::Bind("ctrl-alt-9".into()))?;
    for chord in [
        "ctrl-alt-s",
        "ctrl-alt-w",
        "ctrl-alt-shift-6",
        "ctrl-alt-aa",
    ] {
        assert!(
            case.shortcut("desk", "count", Shortcut::Bind(chord.into()))
                .is_err()
        );
    }
    let pending = case.config.join("plugin-host/policy.pending");
    fs::create_dir(&pending)?;
    assert!(case.shortcut("desk", "count", Shortcut::Unbound).is_err());
    fs::remove_dir(pending)?;
    let expected = [
        ("ctrl-alt-9".into(), "count".into()),
        ("ctrl-alt-s".into(), "stop".into()),
    ]
    .into();
    assert_eq!(case.host.snapshot().plugins["desk"].ui.keys, expected);
    assert_eq!(case.call("desk", "count", Value::Null)?, 2);
    let stale = case.host.entry("desk")?.generation;
    let path = case.config.join("plugins/desk/main.js");
    assert_eq!(fs::read_to_string(&path)?, script);
    fs::write(&path, script.replace("ctrl-alt-k", "ctrl-alt-g"))?;
    case.host.apply(Action::Reload("desk".into()))?;
    assert!(
        case.host
            .apply(Action::SetShortcut {
                id: "desk".into(),
                generation: stale,
                command: "count".into(),
                shortcut: Shortcut::Default,
            })
            .is_err()
    );
    assert_eq!(case.host.snapshot().plugins["desk"].ui.keys, expected);
    drop(case.host);
    case.host = Host::open(&case.config, None)?;
    assert_eq!(case.host.snapshot().plugins["desk"].ui.keys, expected);
    case.shortcut("desk", "count", Shortcut::Unbound)?;
    case.host.apply(Action::Disable("desk".into()))?;
    case.host.apply(Action::Enable("desk".into()))?;
    assert_eq!(
        case.host.snapshot().plugins["desk"].ui.keys,
        [("ctrl-alt-s".into(), "stop".into())].into()
    );
    case.shortcut("desk", "count", Shortcut::Default)?;
    assert_eq!(
        case.host.snapshot().plugins["desk"].ui.keys,
        [
            ("ctrl-alt-g".into(), "count".into()),
            ("ctrl-alt-1".into(), "count".into()),
            ("ctrl-alt-s".into(), "stop".into()),
        ]
        .into()
    );
    Ok(())
}

#[test]
fn conflicting_candidate_can_be_rebound_without_displacing_incumbent() -> Result<()> {
    let mut case = Case::new()?;
    let source = "
        api.commands.register('jump', 'Jump', () => 1);
        api.commands.register('hide', 'Hide', () => 2);
        api.keys.bind('ctrl-alt-j', 'jump');
        api.keys.bind('ctrl-alt-h', 'hide');
    ";
    case.install("first", source, &[])?;
    case.install("second", source, &[])?;
    case.host.apply(Action::Enable("first".into()))?;
    assert!(case.host.apply(Action::Enable("second".into())).is_err());
    let cut = case.host.snapshot();
    assert!(cut.plugins["second"].blocked_shortcuts.contains("jump"));
    assert!(cut.plugins["second"].ui.commands.is_empty());
    assert!(case.call("second", "jump", Value::Null).is_err());
    assert!(
        case.shortcut("second", "jump", Shortcut::Bind("ctrl-alt-h".into()))
            .is_err()
    );
    case.shortcut("second", "jump", Shortcut::Bind("ctrl-alt-n".into()))?;
    case.shortcut("second", "hide", Shortcut::Unbound)?;
    case.host.apply(Action::Reload("second".into()))?;
    assert!(case.shortcut("second", "jump", Shortcut::Default).is_err());
    assert!(
        case.shortcut("first", "hide", Shortcut::Bind("ctrl-alt-n".into()))
            .is_err()
    );
    assert_eq!(
        case.host.snapshot().plugins["second"].ui.keys,
        [("ctrl-alt-n".into(), "jump".into())].into()
    );
    assert_eq!(
        case.host.snapshot().plugins["first"].ui.keys,
        cut.plugins["first"].ui.keys
    );
    // A new default in a later script may collide with this plugin's own
    // user preference; it must not silently replace it.
    fs::write(
        case.config.join("plugins/second/main.js"),
        format!(
            "{source}api.commands.register('other','Other',()=>0);api.keys.bind('ctrl-alt-n','other');"
        ),
    )?;
    assert!(case.host.apply(Action::Reload("second".into())).is_err());
    assert!(!case.host.snapshot().plugins["second"].loaded);
    case.shortcut("second", "other", Shortcut::Unbound)?;
    case.host.apply(Action::Reload("second".into()))?;
    assert_eq!(
        case.host.snapshot().plugins["second"].ui.keys["ctrl-alt-n"],
        "jump"
    );
    assert_eq!(
        case.host.snapshot().plugins["first"].ui.keys,
        cut.plugins["first"].ui.keys
    );
    Ok(())
}

#[test]
fn a_failed_revoke_does_not_leave_the_privileged_vm_running() -> Result<()> {
    let mut case = Case::new()?;
    case.install(
        "tool",
        "api.commands.register('version','Version',()=>api.exec.run(['git','--version']));",
        &["exec"],
    )?;
    case.grant("tool", Permission::Exec, true)?;
    case.host.apply(Action::Enable("tool".into()))?;
    fs::create_dir(case.config.join("plugin-host/policy.pending"))?;
    assert!(case.grant("tool", Permission::Exec, false).is_err());
    assert!(case.call("tool", "version", Value::Null).is_err());
    let cut = case.host.snapshot();
    assert!(!cut.plugins["tool"].loaded && cut.plugins["tool"].error.is_some());
    Ok(())
}

#[tokio::test]
async fn idle_worker_wakes_a_timer_and_drops_it_with_the_instance() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let script = dir.path().join("clock.js");
    fs::write(
        &script,
        "api.status.register('sync','Sync','waiting'); api.timers.every(1000,()=>api.status.set('sync','pulled'));",
    )?;
    let (plugins, mut states) = DesktopPlugins::start(
        dir.path().join("settings"),
        tokio::runtime::Handle::current(),
    );
    plugins.send(Action::Install(script))?;
    plugins.send(Action::Enable("clock".into()))?;
    let timeout = std::time::Duration::from_secs(5);
    tokio::time::timeout(
        timeout,
        states.wait_for(|s| {
            s.plugins
                .get("clock")
                .and_then(|p| p.ui.status.get("sync"))
                .is_some_and(|s| s.text == "pulled")
        }),
    )
    .await??;
    plugins.send(Action::Disable("clock".into()))?;
    tokio::time::timeout(
        timeout,
        states.wait_for(|s| {
            s.plugins
                .get("clock")
                .is_some_and(|p| !p.loaded && p.ui.status.is_empty())
        }),
    )
    .await??;
    drop(plugins);
    tokio::time::timeout(timeout, states.changed())
        .await?
        .unwrap_err();
    Ok(())
}

#[test]
fn a_quiet_replica_syncs_membership_and_keeps_its_cursor_across_reload() -> Result<()> {
    let socket = TcpListener::bind("127.0.0.1:0")?;
    let url = format!("http://{}/changes", socket.local_addr()?);
    // The private HTTP peer verifies what *actually* reached it, not what a guest says it sent.
    let mut case = Case::new()?;
    case.install("replica", r#"
        let session = null;
        api.commands.register('join','Join',input=>{session=input;});
        api.commands.register('roster','Roster',()=>api.storage.get('replica'));
        api.timers.every(1000,()=>{
          if(!session) return;
          const saved = api.storage.get('replica');
          const r = api.network.request({method:'POST',url:session.url,headers:{authorization:'Bearer '+session.ticket},body:JSON.stringify({cursor:saved?.cursor??0})});
          if (r.status === 200) api.storage.set('replica',JSON.parse(r.body));
        });
    "#,&["network"])?;
    case.grant("replica", Permission::Network, true)?;
    case.host.apply(Action::Enable("replica".into()))?;
    let membership = json!({"members":["member-a"],"cursor":19});
    for cursor in [0, 19] {
        case.call(
            "replica",
            "join",
            json!({"url":url,"ticket":"one-use-test"}),
        )?;
        let response = membership.to_string();
        let peer = socket.try_clone()?;
        let receipt = thread::spawn(move || -> Result<(String, Value)> {
            let (mut stream, _) = peer.accept()?;
            let mut reader = BufReader::new(&stream);
            let mut header = String::new();
            loop {
                let mut line = String::new();
                ensure!(reader.read_line(&mut line)? != 0, "unexpected EOF");
                if line == "\r\n" {
                    break;
                }
                header.push_str(&line);
            }
            let n: usize = header
                .lines()
                .filter_map(|s| s.split_once(':'))
                .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
                .unwrap()
                .1
                .trim()
                .parse()?;
            let mut body = vec![0; n];
            reader.read_exact(&mut body)?;
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                response.len(),
                response
            )?;
            Ok((header, serde_json::from_slice(&body)?))
        });
        case.host.tick(case.host.next_tick().unwrap());
        assert_eq!(case.call("replica", "roster", Value::Null)?, membership);
        let (header, body) = receipt.join().unwrap()?;
        assert!(header.starts_with("POST /changes HTTP/1.1\r\n"));
        assert!(
            header
                .to_lowercase()
                .contains("authorization: bearer one-use-test\r\n")
        );
        assert_eq!(body, json!({"cursor":cursor}));
        case.host.apply(Action::Reload("replica".into()))?;
    }
    Ok(())
}

#[test]
fn refused_shortcut_cannot_change_owner_on_restart_or_save() -> Result<()> {
    let mut case = Case::new()?;
    let source = "api.commands.register('go','Go',()=>1);api.keys.bind('ctrl-alt-j','go');";
    case.install("zen", source, &[])?;
    let script = case._dir.path().join("aardvark.js");
    fs::write(&script, source)?;
    case.host.apply(Action::Install(script))?;
    case.host.apply(Action::Enable("zen".into()))?;
    assert!(case.host.apply(Action::Enable("aardvark".into())).is_err());

    // Cold discovery sees aardvark first. Persisting only enabled=true
    // would hand it the key before the incumbent has registered.
    drop(case.host);
    case.host = Host::open(&case.config, None)?;
    let cut = case.host.snapshot();
    assert_eq!(cut.plugins["zen"].ui.keys["ctrl-alt-j"], "go");
    assert!(!cut.plugins["aardvark"].loaded);
    assert!(cut.plugins["aardvark"].blocked_shortcuts.contains("go"));
    assert!(case.call("aardvark", "go", Value::Null).is_err());
    // A retry can discover a pending incumbent edit too. The incumbent's
    // temporary lack of a live VM does not make its key available.
    fs::write(
        case.config.join("plugins/zen/main.js"),
        format!("{source}\n"),
    )?;
    assert!(case.host.apply(Action::Reload("aardvark".into())).is_err());

    case.host.apply(Action::Disable("zen".into()))?;
    fs::write(
        case.config.join("plugins/aardvark.js"),
        format!("{source}\n"),
    )?;
    case.host.discover(None)?;
    assert!(!case.host.snapshot().plugins["aardvark"].loaded);
    // Explicitly retry after releasing the incumbent; future cold starts
    // must now restore the new owner rather than the disabled instance.
    case.host.apply(Action::Reload("aardvark".into()))?;
    drop(case.host);
    case.host = Host::open(&case.config, None)?;
    assert_eq!(
        case.host.snapshot().plugins["aardvark"].ui.keys["ctrl-alt-j"],
        "go"
    );
    Ok(())
}

#[test]
fn mod_edits_and_authority_are_independent_of_installed_packages() -> Result<()> {
    let mut case = Case::new()?;
    let pkg = r#"
        api.storage.set("owner", "package");
        api.commands.register("value", "Value", () => api.storage.get("owner"));
    "#;
    case.install("desk", pkg, &["exec", "network"])?;
    case.grant("desk", Permission::Exec, true)?;
    case.grant("desk", Permission::Network, true)?;
    case.host.apply(Action::Enable("desk".into()))?;
    let pkg_generation = case.host.entry("desk")?.generation;
    let path = case.config.join("mods/desk.js");
    // The next package discovery would retire this instance and its grants.
    // Mod discovery, mod Enable/Reload and config saves must not touch it.
    fs::write(
        case.config.join("plugins/desk/main.js"),
        "throw Error('new package bytes')",
    )?;
    fs::write(
        &path,
        r#"
        api.storage.set("starts", (api.storage.get("starts") ?? 0) + 1);
        api.commands.register("value", "Value", () => [api.storage.get("owner"), api.storage.get("starts")]);
    "#,
    )?;
    let id = "mod:desk";
    case.host.refresh_config();
    assert!(!case.host.snapshot().plugins[id].enabled);
    assert!(case.call(id, "value", Value::Null).is_err());
    case.host.apply(Action::Enable(id.into()))?;
    assert_eq!(case.call(id, "value", Value::Null)?, json!([null, 1]));
    for permission in [Permission::Exec, Permission::Network] {
        assert!(case.grant(id, permission, true).is_err());
    }
    case.host.refresh_config();
    assert_eq!(case.call(id, "value", Value::Null)?, json!([null, 1]));
    case.host.apply(Action::Reload(id.into()))?;
    assert_eq!(case.call(id, "value", Value::Null)?, json!([null, 2]));
    assert_eq!(case.call("desk", "value", Value::Null)?, "package");
    assert_eq!(case.host.entry("desk")?.generation, pkg_generation);
    assert_eq!(
        case.host.snapshot().plugins["desk"].grants,
        [Permission::Exec, Permission::Network].into()
    );
    Ok(())
}

#[test]
fn rejected_mod_saves_keep_commands_cut_and_durable_store_until_atomic_replacement() -> Result<()> {
    let mut case = Case::new()?;
    let path = case.config.join("mods/counter.js");
    let id = "mod:counter";
    fs::write(
        &path,
        r#"
        api.storage.set("value", "old");
        let frames = 0;
        api.events.subscribe(() => ++frames);
        api.commands.register("show", "Show", () => [api.storage.get("value"), frames]);
        api.keys.bind("ctrl-alt-c", "show");
        api.menus.register("tools", "Tools", ["show"]);
    "#,
    )?;
    case.host.apply(Action::Enable(id.into()))?;
    case.host
        .notify(Frame::Snapshot(vec![observed(1, 2, AgentState::Working)]));
    let gen_before = case.host.entry(id)?.generation;
    case.install(
        "keys",
        "api.commands.register('other','Other',()=>0);api.keys.bind('ctrl-alt-x','other');",
        &[],
    )?;
    case.host.apply(Action::Enable("keys".into()))?;
    for (i, bad) in [
        &b"api.storage.set('value', 'bad init');throw Error('init failed');"[..],
        &b"api.storage.set('value','bad menu');api.menus.register('m','Menu',['missing']);"[..],
        &b"api.storage.set('value', 'bad shortcut');api.commands.register('x','X',()=>0);api.keys.bind('ctrl-alt-x','x');"[..],
        &b"api.events.subscribe(f=>{api.storage.set('value','bad cut');throw Error('cut failed')});"[..],
        &[0xff][..],
    ].into_iter().enumerate() {
        fs::write(&path, bad)?;
        case.host.refresh_config();
        // An unrelated second save must neither clear the rejected-file
        // diagnostic nor disable the old hook/menu/command generation.
        case.host.refresh_config();
        let snapshot = case.host.snapshot();
        let info = &snapshot.plugins[id];
        assert!(info.loaded && info.enabled && info.error.is_some());
        assert!(snapshot.problems.iter().any(|p| p.contains(id) && p.contains("keeping last working mod")));
        assert_eq!(info.generation, gen_before);
        assert_eq!(info.ui.menus["tools"].commands, ["show"]);
        case.host.notify(Frame::Change(AgentChange::Transition(observed(1, 2, AgentState::Blocked))));
        assert_eq!(case.call(id, "show", Value::Null)?, json!(["old", i + 2]));
    }
    // A fresh VM reopens the durable store, not the old broker's memory.
    // Initial subscriptions must see the latest cut and their staged writes.
    fs::write(
        &path,
        r#"
        api.storage.set("value", api.storage.get("value") + "/new");
        api.events.subscribe(f => {
            if (f.type === "subscribed") api.storage.set("value", api.storage.get("value") + "/" + f.states[0].state);
        });
        api.commands.register("next", "Next", () => api.storage.get("value"));
        api.keys.bind("ctrl-alt-c", "next");
    "#,
    )?;
    case.host.refresh_config();
    assert_eq!(case.call(id, "next", Value::Null)?, "old/new/blocked");
    let replaced = case.host.snapshot();
    assert!(
        replaced.plugins[id].error.is_none()
            && !replaced.plugins[id].ui.menus.contains_key("tools")
    );
    assert!(!replaced.problems.iter().any(|p| p.contains(id)));
    assert!(case.call(id, "show", Value::Null).is_err());
    assert!(
        case.host
            .apply(Action::Invoke {
                id: id.into(),
                generation: gen_before,
                command: "next".into(),
                args: Value::Null,
            })
            .unwrap_err()
            .to_string()
            .contains("changed")
    );
    drop(case.host);
    case.host = Host::open(&case.config, None)?;
    assert_eq!(case.call(id, "next", Value::Null)?, "old/new/blocked/new");
    Ok(())
}

#[test]
fn disabled_deleted_and_cloned_mods_never_execute_until_enabled() -> Result<()> {
    let mut case = Case::new()?;
    let source = r#"
        api.storage.set("starts", (api.storage.get("starts") ?? 0) + 1);
        api.commands.register("starts", "Starts", () => api.storage.get("starts"));
    "#;
    let path = case.config.join("mods/count.js");
    fs::write(&path, source)?;
    case.host.apply(Action::Enable("mod:count".into()))?;
    case.host.apply(Action::Disable("mod:count".into()))?;
    fs::write(&path, format!("{source}\n// edited"))?;
    case.host.refresh_config();
    drop(case.host);
    case.host = Host::open(&case.config, None)?;
    assert!(!case.host.snapshot().plugins["mod:count"].loaded);
    case.host.apply(Action::Enable("mod:count".into()))?;
    assert_eq!(case.call("mod:count", "starts", Value::Null)?, 2);
    case.host.apply(Action::CloneMod {
        source: "count".into(),
        name: "copy".into(),
    })?;
    assert!(!case.host.snapshot().plugins["mod:copy"].loaded);
    fs::remove_file(&path)?;
    case.host.refresh_config();
    assert!(!case.host.snapshot().plugins.contains_key("mod:count"));
    fs::write(&path, source)?;
    drop(case.host);
    case.host = Host::open(&case.config, None)?;
    assert!(!case.host.snapshot().plugins["mod:count"].enabled);
    case.host.apply(Action::Enable("mod:copy".into()))?;
    assert_eq!(case.call("mod:copy", "starts", Value::Null)?, 1);
    Ok(())
}

#[test]
fn unreadable_reference_blocks_guest_code_until_repaired() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let reference = dir.path().join("AGENTS.md");
    fs::create_dir(&reference)?;
    let mut host = Host::open(dir.path(), None)?;
    assert!(
        host.snapshot()
            .problems
            .iter()
            .any(|p| p.contains("AGENTS.md"))
    );
    fs::write(
        dir.path().join("mods/hello.js"),
        "api.commands.register('hi','Hi',()=>42);",
    )?;
    assert!(host.apply(Action::Enable("mod:hello".into())).is_err());
    assert!(!host.snapshot().plugins["mod:hello"].loaded);
    fs::remove_dir(&reference)?;
    host.refresh_config();
    assert!(reference.is_file());
    host.apply(Action::Reload("mod:hello".into()))?;
    assert!(host.snapshot().plugins["mod:hello"].loaded);
    assert!(
        !host
            .snapshot()
            .problems
            .iter()
            .any(|p| p.contains("AGENTS.md"))
    );
    Ok(())
}

#[test]
fn scoped_file_events_preserve_other_inventory_and_diagnostics() -> Result<()> {
    let mut case = Case::new()?;
    let mods = case.config.join("mods");
    let path = mods.join("watch.js");
    let selector = case.config.join("window.json");
    let command = |n| format!("api.commands.register('value','Value',()=>{n});");
    fs::write(&path, command(1))?;
    case.host.apply(Action::Enable("mod:watch".into()))?;
    fs::write(&selector, "{")?;
    fs::write(&path, command(2))?;
    case.host.files_changed(true, false);
    assert_eq!(case.call("mod:watch", "value", Value::Null)?, 1);
    assert!(
        case.host
            .snapshot()
            .problems
            .iter()
            .any(|p| p.contains("window.json"))
    );

    fs::write(&selector, r#"{"layout":"default"}"#)?;
    case.host.files_changed(false, true);
    assert_eq!(case.call("mod:watch", "value", Value::Null)?, 2);
    assert!(
        case.host
            .snapshot()
            .problems
            .iter()
            .any(|p| p.contains("window.json"))
    );
    // A non-directory is not an empty inventory or permission to forget an
    // enabled mod. A layout notification cannot clear the directory error.
    let moved = case.config.join("saved-mods");
    fs::rename(&mods, &moved)?;
    fs::write(&mods, "")?;
    case.host.files_changed(false, true);
    let generation = case.host.entry("mod:watch")?.generation;
    assert_eq!(case.call("mod:watch", "value", Value::Null)?, 2);
    fs::remove_file(&mods)?;
    fs::rename(&moved, &mods)?;
    case.host.files_changed(true, false);
    let cut = case.host.snapshot();
    assert!(!cut.problems.iter().any(|p| p.contains("window.json")));
    assert!(cut.problems.iter().any(|p| p.contains("Mod discovery")));
    case.host.files_changed(false, true);
    assert!(
        !case
            .host
            .snapshot()
            .problems
            .iter()
            .any(|p| p.contains("Mod discovery"))
    );
    assert_eq!(case.host.entry("mod:watch")?.generation, generation);
    Ok(())
}

#[test]
fn board_pages_running_classified_agents_and_reconciles_on_shrink() -> Result<()> {
    let mut case = Case::new()?;
    let owner = "agent-status";
    case.host.apply(Action::Install(
        case.config.join("examples/agent-status.js"),
    ))?;
    case.host.apply(Action::Enable(owner.into()))?;
    // All rows deliberately share one session. Indexing by session alone
    // would lose the final pane; indexing by JS Number would alias these IDs.
    let base = 1u64 << 54;
    let roster: Vec<_> = (0..62)
        .map(|i| astynomux_client::RunningPane {
            session: 1,
            pane: base + i,
            name: "crew".into(),
            model: Some(format!("Model {i}")),
            agent: false,
        })
        .collect();
    case.host.notify_roster(roster.clone());
    case.host.notify(Frame::Snapshot(
        (0..61)
            .map(|i| observed(1, base + i, AgentState::Working))
            .collect(),
    ));
    let models = |host: &Host| -> Vec<String> {
        let cut = host.snapshot();
        let View::List { children } = &cut.plugins[owner].ui.panes["board"].view else {
            panic!("board should fit the tree budget");
        };
        children
            .iter()
            .filter_map(|row| match row {
                View::Row { children } => match children.as_slice() {
                    [
                        View::Text { .. },
                        View::StatusChip { .. },
                        View::Text { text },
                    ] => Some(text.clone()),
                    _ => None,
                },
                _ => None,
            })
            .collect()
    };
    assert_eq!(
        models(&case.host),
        (0..60).map(|i| format!("Model {i}")).collect::<Vec<_>>()
    );
    case.call(owner, "next", Value::Null)?;
    assert_eq!(models(&case.host), ["Model 60"]);
    case.host.notify_roster(roster[..1].to_vec());
    assert_eq!(models(&case.host), ["Model 0"]);
    case.host.notify(Frame::Disconnected("offline".into()));
    assert!(
        matches!(&case.host.snapshot().plugins[owner].ui.panes["board"].view,
        View::Text {text} if text.contains("Waiting for daemon"))
    );
    case.host.notify(Frame::Snapshot(vec![]));
    assert!(
        matches!(&case.host.snapshot().plugins[owner].ui.panes["board"].view,
        View::Text {text} if text.contains("No running agents"))
    );
    Ok(())
}

#[test]
fn mod_revert_preserves_live_closures_and_cold_fallback_keeps_rejected_bytes() -> Result<()> {
    let mut case = Case::new()?;
    let path = case.config.join("mods/editor.js");
    let good = "let n=0; api.commands.register('next','Next',()=>++n);";
    let bad = "// unfinished edit\napi.commands.missing();\napi.exec.run([]);";
    let id = "mod:editor";
    fs::write(&path, good)?;
    case.host.apply(Action::Enable(id.into()))?;
    assert_eq!(case.call(id, "next", Value::Null)?, 1);
    fs::write(&path, bad)?;
    case.host.files_changed(false, true);
    let notice = case.host.snapshot().validation.pop().unwrap();
    assert!(
        notice.can_revert
            && notice.message.contains("editor.js:2")
            && notice.message.contains("editor.js:3"),
        "{}",
        notice.message
    );
    case.host.apply(Action::Revert(notice.path))?;
    assert_eq!(fs::read_to_string(&path)?, good);
    assert_eq!(case.call(id, "next", Value::Null)?, 2);
    drop(case.host);
    fs::write(&path, bad)?;
    case.host = Host::open(&case.config, None)?;
    assert_eq!(case.call(id, "next", Value::Null)?, 1);
    assert_eq!(fs::read_to_string(&path)?, bad);
    assert!(
        case.host.snapshot().validation[0]
            .message
            .contains("keeping last working mod")
    );
    Ok(())
}

#[test]
fn render_failure_requires_an_explicit_check_of_the_exact_repair() -> Result<()> {
    let mut case = Case::new()?;
    let path = case.config.join("plugins/board.js");
    let broken = "api.panes.registerRenderer('board','Board',1,()=>{\nthrow Error('boom')});\napi.commands.register('alive','Alive',()=>42);";
    let good = "api.panes.registerRenderer('board','Board',1,()=>({type:'text',text:'repaired'}));";
    fs::write(&path, broken)?;
    case.host.apply(Action::Enable("board".into()))?;
    assert!(
        matches!(&case.host.snapshot().plugins["board"].ui.panes["board"].view, View::RenderError{message} if message.contains("board.js:2:") && message.contains("boom"))
    );
    assert_eq!(case.call("board", "alive", Value::Null)?, 42);
    assert!(format!("{:#}", check_file(&case.config, &path).unwrap_err()).contains("boom"));
    fs::write(&path, good)?;
    assert!(case.host.apply(Action::Reload("board".into())).is_err());
    assert_eq!(case.call("board", "alive", Value::Null)?, 42);
    check_file(&case.config, &path)?;
    fs::write(&path, format!("{good}\n"))?;
    assert!(case.host.apply(Action::Reload("board".into())).is_err());
    fs::write(&path, good)?;
    case.host.apply(Action::Reload("board".into()))?;
    assert!(
        matches!(&case.host.snapshot().plugins["board"].ui.panes["board"].view, View::Text{text} if text == "repaired")
    );
    Ok(())
}

#[test]
fn offline_check_cannot_resolve_a_removed_or_changed_provider_from_the_last_cut() -> Result<()> {
    let mut case = Case::new()?;
    let script = case.config.join("mods/surface.js");
    fs::write(
        &script,
        "api.panes.register('board','Board',{type:'text',text:'hello'});",
    )?;
    case.host.apply(Action::Enable("mod:surface".into()))?;
    let layout = case.config.join("layouts/desk.json");
    let mut document = window_config::WindowLayout::default();
    document.pane_grid.panes.push("mod:surface.board".into());
    fs::write(&layout, serde_json::to_string(&document)?)?;
    check_file(&case.config, &layout)?;
    drop(case.host);
    check_file(&case.config, &layout)?;
    fs::write(&script, "// board removed")?;
    assert!(
        format!("{:#}", check_file(&case.config, &layout).unwrap_err())
            .contains("mod:surface.board")
    );
    fs::remove_file(&script)?;
    assert!(
        format!("{:#}", check_file(&case.config, &layout).unwrap_err())
            .contains("mod:surface.board")
    );
    Ok(())
}

#[test]
fn unchanged_save_applies_the_exact_mod_authorized_by_check() -> Result<()> {
    let mut case = Case::new()?;
    let path = case.config.join("mods/probe.js");
    let id = "mod:probe";
    fs::write(
        &path,
        "api.panes.registerRenderer('board','Board',1,()=>{throw Error('fault')});",
    )?;
    case.host.apply(Action::Enable(id.into()))?;
    let repair = "api.panes.registerRenderer('board','Board',1,()=>({type:'text',text:'fixed'}));";
    fs::write(&path, repair)?;
    case.host.files_changed(false, true);
    let cut = case.host.snapshot();
    let broken = &cut.plugins[id];
    assert!(matches!(
        broken.ui.panes["board"].view,
        View::RenderError { .. }
    ));
    case.host.apply(Action::Check(path.clone()))?;
    assert_eq!(case.host.entries[id].generation, broken.generation);
    fs::write(&path, repair)?;
    case.host.files_changed(false, true);
    let cut = case.host.snapshot();
    assert!(cut.plugins[id].generation != broken.generation);
    assert!(matches!(&cut.plugins[id].ui.panes["board"].view,View::Text{text} if text == "fixed"));
    Ok(())
}

#[test]
fn unrecoverable_save_keeps_the_old_generation_and_its_private_store() -> Result<()> {
    let mut case = Case::new()?;
    let id = "mod:counter";
    let path = case.config.join("mods/counter.js");
    let source =
        "api.storage.set('n',1); api.commands.register('get','Get',()=>api.storage.get('n'));";
    fs::write(&path, source)?;
    case.host.apply(Action::Enable(id.into()))?;
    let generation = case.host.entries[id].generation;
    let checkpoint = case.config.join("plugin-host/validation/mod-counter.js");
    fs::remove_file(&checkpoint)?;
    fs::create_dir(checkpoint)?;
    fs::write(&path, source.replace("'n',1", "'n',2"))?;
    case.host.files_changed(false, true);
    assert_eq!(case.host.entries[id].generation, generation);
    assert_eq!(case.call(id, "get", Value::Null)?, 1);
    let (independent, _) = Broker::for_mod("counter", case.host.catalog.state_dir())?;
    assert_eq!(
        independent.invoke(
            "storage.get",
            json!("n"),
            Instant::now() + std::time::Duration::from_secs(2)
        )?,
        1
    );
    Ok(())
}

#[test]
fn config_install_selects_only_valid_layouts_and_never_replaces_user_files() -> Result<()> {
    let mut case = Case::new()?;
    let source = case._dir.path().join("workshop.json");
    let good = include_str!("../examples/kanban.json");
    fs::write(&source, good)?;
    case.host.apply(Action::Install(source.clone()))?;
    let installed = case.config.join("layouts/workshop.json");
    assert_eq!(fs::read_to_string(&installed)?, good);
    assert_eq!(case.host.snapshot().window.active, "workshop");
    case.host.apply(Action::SelectLayout("default".into()))?;

    fs::write(&source, window_config::DEFAULT_JSON)?;
    assert!(case.host.apply(Action::Install(source)).is_err());
    assert_eq!(fs::read_to_string(&installed)?, good);
    let invalid = case._dir.path().join("invalid.json");
    fs::write(&invalid, "{}")?;
    assert!(case.host.apply(Action::Install(invalid)).is_err());
    assert!(!case.config.join("layouts/invalid.json").exists());
    assert_eq!(case.host.snapshot().window.active, "default");
    Ok(())
}

#[test]
fn external_mod_install_checks_authority_and_does_not_inherit_enablement() -> Result<()> {
    let mut case = Case::new()?;
    let folder = case._dir.path().join("mods");
    fs::create_dir(&folder)?;
    let script = folder.join("triage.js");
    let installed = case.config.join("mods/triage.js");
    fs::write(
        &script,
        "api.network.request({method:'GET',url:'https://example.org'});",
    )?;
    assert!(case.host.apply(Action::Install(script.clone())).is_err());
    assert!(!installed.exists());

    let good = include_str!("../examples/longest-waiting.js");
    fs::write(&script, good)?;
    case.host.apply(Action::Install(script.clone()))?;
    assert!(!case.host.snapshot().plugins["mod:triage"].loaded);
    case.host.apply(Action::Enable("mod:triage".into()))?;
    assert!(case.host.snapshot().plugins["mod:triage"].loaded);
    fs::remove_file(&installed)?;
    case.host.apply(Action::Install(script))?;
    let cut = case.host.snapshot();
    assert!(!cut.plugins["mod:triage"].enabled && !cut.plugins["mod:triage"].loaded);
    assert_eq!(fs::read_to_string(installed)?, good);
    Ok(())
}
