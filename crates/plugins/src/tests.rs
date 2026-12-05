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
            host: Host::open(&config)?,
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
        self.host.apply(Action::Install(folder))
    }

    fn call(&mut self, id: &str, cmd: &str, args: Value) -> Result<Value> {
        let generation = self.host.entry(id)?.generation;
        let message = self.host.apply(Action::Invoke {
            id: id.into(),
            generation,
            command: cmd.into(),
            args,
        })?;
        Ok(serde_json::from_str(
            message.strip_prefix(&format!("{id}.{cmd}: ")).unwrap(),
        )?)
    }

    fn grant(&mut self, id: &str, permission: Permission, allow: bool) -> Result<String> {
        self.host.apply(Action::Grant {
            id: id.into(),
            generation: self.host.entry(id)?.generation,
            permission,
            allow,
        })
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
    println!("{}", case.host.apply(Action::Enable("desk".into()))?);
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
    println!("{}", case.host.apply(Action::Disable("desk".into()))?);
    assert_eq!(
        case.host.snapshot().plugins["desk"].ui.as_ref(),
        &Contributions::default()
    );
    assert!(!case.host.has_hooks());
    assert!(case.call("desk", &command, Value::Null).is_err());
    case.host.apply(Action::Enable("desk".into()))?;
    println!("{}", case.host.apply(Action::Reload("desk".into()))?);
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
    let reopened = Host::open(&config)?;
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
        api.commands.register("process", "Process", () => api.exec.run(["git","--version"]));
        api.commands.register("request", "Request", () => api.network.request({method:"GET",url:"file:///"}));
    "#,
    )?;
    let id = "mod:desk";
    case.host.refresh_config();
    assert!(!case.host.snapshot().plugins[id].enabled);
    assert!(case.call(id, "value", Value::Null).is_err());
    case.host.apply(Action::Enable(id.into()))?;
    assert_eq!(case.call(id, "value", Value::Null)?, json!([null, 1]));
    for (command, permission) in [
        ("process", Permission::Exec),
        ("request", Permission::Network),
    ] {
        assert!(case.grant(id, permission, true).is_err());
        let err = case.call(id, command, Value::Null).unwrap_err();
        assert!(format!("{err:#}").contains("must be declared and granted"));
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
    case.host = Host::open(&case.config)?;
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
    case.host = Host::open(&case.config)?;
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
    case.host = Host::open(&case.config)?;
    assert!(!case.host.snapshot().plugins["mod:count"].enabled);
    case.host.apply(Action::Enable("mod:copy".into()))?;
    assert_eq!(case.call("mod:copy", "starts", Value::Null)?, 1);
    Ok(())
}

#[test]
fn reference_write_failure_does_not_disable_the_host() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let reference = dir.path().join("AGENTS.md");
    fs::create_dir(&reference)?;
    let mut host = Host::open(dir.path())?;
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
    host.apply(Action::Enable("mod:hello".into()))?;
    assert!(host.snapshot().plugins["mod:hello"].loaded);
    fs::remove_dir(&reference)?;
    host.refresh_config();
    assert!(reference.is_file());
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
