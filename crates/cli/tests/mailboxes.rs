//! Mail is an addressed, replayable stream, not another global subscription.
#[allow(dead_code)]
#[path = "daemon_e2e/harness.rs"]
mod harness;

use anyhow::{Result, bail};
use astynomux_core::agent::{ADAPTER_ENV, AgentState, Observation, RUN_ENV};
use astynomux_core::mail::MailBody;
use astynomux_core::protocol::{Reply, Request, read_reply};
use astynomux_core::transport::Stream;
use harness::{DEADLINE, Sandbox, connection, published};
use tokio::io::BufReader;
use tokio::time::timeout;

async fn control(case: &Sandbox, request: Request) -> Result<Reply> {
    let mut stream = connection(&case.socket(), &request).await?;
    Ok(read_reply(&mut stream)
        .await?
        .expect("missing control reply"))
}

async fn session(case: &Sandbox, name: &str) -> Result<u64> {
    let reply = control(
        case,
        Request::Create {
            name: name.into(),
            repo: None,
            adapter: Some("pi".into()),
            tsp: false,
            command: vec![
                std::env::current_exe()?
                    .into_os_string()
                    .into_string()
                    .unwrap(),
                "--list".into(),
            ],
            cols: 20,
            rows: 5,
        },
    )
    .await?;
    let Reply::Created { session } = reply else {
        bail!("create: {reply:?}")
    };
    Ok(session.id)
}

async fn send(case: &Sandbox, from: u64, to: u64, text: &str) -> Result<u64> {
    let reply = control(
        case,
        Request::SendMessage {
            from,
            to,
            text: text.into(),
        },
    )
    .await?;
    let Reply::Sent { sequence } = reply else {
        bail!("send: {reply:?}")
    };
    Ok(sequence)
}

async fn open(case: &Sandbox, id: u64, cursor: u64) -> Result<BufReader<Stream>> {
    let mut peer = connection(
        &case.socket(),
        &Request::Inbox {
            session: id,
            after: cursor,
        },
    )
    .await?;
    assert!(
        matches!(read_reply(&mut peer).await?, Some(Reply::InboxReady { session, after }) if (session, after) == (id, cursor))
    );
    Ok(peer)
}

async fn delivery(
    peer: &mut BufReader<Stream>,
    from: u64,
    to: u64,
    seq: u64,
    text: &str,
) -> Result<()> {
    let Some(Reply::Delivery { message }) = read_reply(peer).await? else {
        bail!("expected mail {seq}")
    };
    assert_eq!(
        (message.from, message.to, message.sequence),
        (from, to, seq)
    );
    assert!(matches!(&message.body, MailBody::Text { text: value } if value == text));
    Ok(())
}

#[tokio::test]
async fn resume_races_concurrent_senders_without_skipping_repeating_or_leaking_mail() -> Result<()>
{
    let case = Sandbox::new()?;
    std::fs::write(
        case.config(),
        "data_dir = 'data'\nsocket_path = 'private/sock'\n",
    )?;
    let mut daemon = case.start(Some(&case.config())).await?;
    timeout(DEADLINE, async {
        let a = session(&case, "reader-a").await?;
        let b = session(&case, "reader-b").await?;
        let c = session(&case, "reader-c").await?;
        assert_eq!(send(&case, c, a, "private to A").await?, 1);
        assert_eq!(send(&case, a, b, "offline B\n界").await?, 1);
        let mut reader = open(&case, b, 0).await?;
        delivery(&mut reader, a, b, 1, "offline B\n界").await?;
        drop(reader);
        assert_eq!(send(&case, c, b, "disconnected").await?, 2);
        let (mut reader, a_seq, c_seq) = tokio::try_join!(
            open(&case, b, 1), send(&case, a, b, "from A"), send(&case, c, b, "from C"),
        )?;
        assert_eq!(send(&case, a, b, "live").await?, 5);
        delivery(&mut reader, c, b, 2, "disconnected").await?;
        let mut committed = [(a_seq, a, "from A"), (c_seq, c, "from C")];
        committed.sort_unstable();
        for ((sequence, from, text), expected) in committed.into_iter().zip(3..=4) {
            assert_eq!(sequence, expected);
            delivery(&mut reader, from, b, expected, text).await?;
        }
        delivery(&mut reader, a, b, 5, "live").await?;
        let mut other = open(&case, a, 0).await?;
        delivery(&mut other, c, a, 1, "private to A").await?;
        // A cursor valid for B is not valid for A.
        assert!(matches!(control(&case, Request::Inbox { session: a, after: 5 }).await?, Reply::Error { code, .. } if code == "invalid_request"));
        for (id, stream) in [(b, &mut reader), (a, &mut other)] {
            assert!(matches!(control(&case, Request::Kill { session: id }).await?, Reply::Ok));
            assert!(matches!(read_reply(stream).await?, Some(Reply::InboxClosed { session }) if session == id));
            assert!(read_reply(stream).await?.is_none());
        }
        for (from, to) in [(a, c), (c, a)] {
            let reply = control(&case, Request::SendMessage { from, to, text: "rejected".into() }).await?;
            assert!(matches!(reply, Reply::Error { code, .. } if code == "not_found"));
        }
        anyhow::Ok(())
    }).await??;
    daemon.kill().await?;
    Ok(())
}

// The test child publishes only its native route, not a simulated transition.
#[test]
#[ignore = "slave-side executable for mailboxes"]
fn publish_route() -> Result<()> {
    let dir = std::path::PathBuf::from(std::env::var_os("ASTYNOMUX_TEST_ROOT").unwrap());
    let path = dir.join(std::env::var(ADAPTER_ENV)?);
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, std::env::var(RUN_ENV)?)?;
    std::fs::rename(tmp, path)?;
    Ok(())
}

fn report(run: &str) -> Request {
    Request::HelperReport {
        run: run.into(),
        report: "recipient only\n✓".into(),
    }
}

async fn rejected(case: &Sandbox, request: Request, expected: &str) -> Result<()> {
    let reply = control(case, request).await?;
    assert!(
        matches!(&reply, Reply::Error { code, .. } if code == expected),
        "{reply:?}"
    );
    Ok(())
}

#[tokio::test]
async fn only_current_working_helper_root_can_commit_the_private_report_and_public_transition()
-> Result<()> {
    let case = Sandbox::new()?;
    let fixture = vec![
        std::env::current_exe()?
            .into_os_string()
            .into_string()
            .unwrap(),
        "--ignored".into(),
        "--exact".into(),
        "publish_route".into(),
    ];
    std::fs::write(
        case.config(),
        format!(
            "data_dir = 'data'\nsocket_path = 'private/sock'\n[harnesses]\npi = {}\n",
            serde_json::to_string(&fixture)?
        ),
    )?;
    let mut daemon = case.start(Some(&case.config())).await?;
    timeout(DEADLINE, async {
        let coordinator = session(&case, "coordinator").await?;
        let Reply::Created { session: helper } = control(&case, Request::SpawnHelper {
            coordinator, name: "helper".into(), harness: "pi".into(), task: "Test task".into(), repo: None,
        }).await? else { bail!("helper not created") };
        let run = published(&case.path("pi")).await?;
        let mut states = connection(&case.socket(), &Request::Subscribe).await?;
        assert!(matches!(read_reply(&mut states).await?, Some(Reply::Subscribed { states }) if states.is_empty()));
        rejected(&case, report(&run), "conflict").await?;

        let reply = control(&case, Request::Split {
            session: helper.id, pane: None, axis: astynomux_core::Axis::Horizontal,
            tsp: false,
            adapter: Some("codex".into()), command: fixture.clone(),
        }).await?;
        assert!(matches!(reply, Reply::Created { .. }));
        let sibling = published(&case.path("codex")).await?;
        rejected(&case, Request::HelperStart { run: sibling.clone() }, "invalid_request").await?;
        rejected(&case, report(&sibling), "invalid_request").await?;

        let start = || Request::HelperStart { run: run.clone() };
        let observe = |state| Request::Observe { run: run.clone(), observation: Observation::new(state) };
        for request in [observe(AgentState::Working), start(), report(&run), observe(AgentState::Done)] {
            assert!(matches!(control(&case, request).await?, Reply::Ok));
        }
        rejected(&case, report(&run), "conflict").await?;
        let Some(Reply::AgentEvent { event: working }) = read_reply(&mut states).await? else { bail!("missing Working") };
        assert_eq!(working.state, AgentState::Working);
        let Some(Reply::AgentEvent { event: done }) = read_reply(&mut states).await? else { bail!("missing Done") };
        assert_eq!((done.previous, done.state), (Some(AgentState::Working), AgentState::Done));
        assert_eq!((done.session, done.pane, done.detail.as_deref()), (helper.id, helper.pane, None));
        let mut inbox = open(&case, coordinator, 0).await?;
        let Some(Reply::Delivery { message }) = read_reply(&mut inbox).await? else { bail!("missing addressed report") };
        assert_eq!((message.sequence, message.from, message.to), (1, helper.id, coordinator));
        assert!(matches!(&message.body, MailBody::Report { event, report } if event == &done && report == "recipient only\n✓"));
        assert_eq!(send(&case, helper.id, coordinator, "after report").await?, 2);
        delivery(&mut inbox, helper.id, coordinator, 2, "after report").await?;

        // Wait for actual primary exit, then reuse the same pane with a new run.
        loop {
            let Reply::Session { session } = control(&case, Request::Inspect { session: helper.id }).await? else { bail!("inspect failed") };
            if !session.panes.iter().find(|p| p.metadata.id == helper.pane).unwrap().running { break }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        std::fs::remove_file(case.path("pi"))?;
        assert!(matches!(control(&case, Request::Respawn { session: helper.id, pane: Some(helper.pane) }).await?, Reply::Ok));
        let new_run = published(&case.path("pi")).await?;
        rejected(&case, start(), "not_found").await?;
        rejected(&case, report(&run), "not_found").await?;
        rejected(&case, report(&new_run), "conflict").await?;
        assert!(matches!(control(&case, Request::HelperStart { run: new_run.clone() }).await?, Reply::Ok));
        assert!(matches!(read_reply(&mut states).await?, Some(Reply::AgentCleared { pane, .. }) if pane == helper.pane));
        assert!(matches!(read_reply(&mut states).await?, Some(Reply::AgentEvent { event }) if event.previous.is_none() && event.state == AgentState::Working));
        assert!(matches!(control(&case, Request::Kill { session: coordinator }).await?, Reply::Ok));
        rejected(&case, report(&new_run), "not_found").await?;
        let Reply::Session { session } = control(&case, Request::Inspect { session: helper.id }).await? else { bail!("inspect failed") };
        let root = session.panes.iter().find(|p| p.metadata.id == helper.pane).unwrap();
        assert_eq!(root.agent.as_ref().unwrap().state, AgentState::Working);
        anyhow::Ok(())
    }).await??;
    daemon.kill().await?;
    Ok(())
}
