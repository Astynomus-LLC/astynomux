use std::ffi::OsString;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use astynomux_core::agent;
use astynomux_core::handoff::HandoffInput;
use astynomux_core::mail::MailBody;
use astynomux_core::protocol::{Reply, Request, read_reply, write_reply};
use tokio::io::BufReader;

use super::{USAGE, control, control_ok, open, session, text};

pub(super) async fn helper_ingress(
    command: &str,
    mut args: impl Iterator<Item = OsString>,
) -> Result<()> {
    let socket =
        PathBuf::from(std::env::var_os(agent::SOCKET_ENV).context("not in a native helper pane")?);
    let run = std::env::var(agent::RUN_ENV).context("missing helper generation")?;
    let req = if command == "start-task" {
        Request::HelperStart { run }
    } else {
        Request::HelperReport {
            run,
            report: text(args.next().context(USAGE)?)?,
        }
    };
    ensure!(args.next().is_none(), "{USAGE}");
    control_ok(&socket, &req).await
}

pub(super) async fn run(
    command: &str,
    socket: &Path,
    mut args: impl Iterator<Item = OsString>,
) -> Result<()> {
    let req = match command {
        "handoff" => {
            let source = session(args.next())?;
            let name = text(args.next().context(USAGE)?)?;
            let harness = text(args.next().context(USAGE)?)?;
            let task = text(args.next().context(USAGE)?)?;
            let context_summary = text(args.next().context(USAGE)?)?;
            let definition_of_done = text(args.next().context(USAGE)?)?;
            let files_changed = args
                .map(|s| text(s).map(PathBuf::from))
                .collect::<Result<_>>()?;
            Request::Handoff {
                source,
                name,
                harness,
                input: HandoffInput {
                    task,
                    context_summary,
                    files_changed,
                    definition_of_done,
                },
            }
        }
        "helper" => {
            let coordinator = session(args.next())?;
            let name = text(args.next().context(USAGE)?)?;
            let harness = text(args.next().context(USAGE)?)?;
            let task = text(args.next().context(USAGE)?)?;
            let repo = match args.next() {
                None => None,
                Some(flag) if flag == "--repo" => {
                    Some(std::path::absolute(args.next().context(USAGE)?)?)
                }
                _ => bail!("{USAGE}"),
            };
            ensure!(args.next().is_none(), "{USAGE}");
            Request::SpawnHelper {
                coordinator,
                name,
                harness,
                task,
                repo,
            }
        }
        "message" => {
            let from = session(args.next())?;
            let to = session(args.next())?;
            let text = text(args.next().context(USAGE)?)?;
            ensure!(args.next().is_none(), "{USAGE}");
            Request::SendMessage { from, to, text }
        }
        "inbox" | "receive" | "wait-report" => {
            let target = session(args.next())?;
            let helper = if command == "wait-report" {
                Some(session(args.next())?)
            } else {
                None
            };
            let after = args
                .next()
                .map(|v| {
                    text(v)?
                        .parse::<u64>()
                        .context("expected a mailbox sequence")
                })
                .transpose()?
                .unwrap_or(0);
            ensure!(args.next().is_none(), "{USAGE}");
            return inbox(socket, target, after, command == "inbox", helper).await;
        }
        "schedules" => {
            ensure!(args.next().is_none(), "{USAGE}");
            Request::ListSchedules
        }
        _ => bail!("unknown command {command:?}\n{USAGE}"),
    };
    let reply = control(socket, &req).await?;
    match (command, &reply) {
        ("helper", Reply::Created { session }) => println!("{}", session.id),
        ("message", Reply::Sent { sequence }) => println!("{sequence}"),
        ("handoff", Reply::HandedOff { .. }) | ("schedules", Reply::Schedules { .. }) => {
            write_reply(&mut tokio::io::stdout(), &reply).await?;
        }
        _ => bail!("unexpected daemon reply to {command}"),
    }
    Ok(())
}

// The private stream is independent of both `attach` and global `watch`.
// Filtering a helper's report here does not consume other sessions' messages
// or advance anyone else's cursor (including another tool in this session).
async fn inbox(
    socket: &Path,
    session: u64,
    after: u64,
    follow: bool,
    helper: Option<u64>,
) -> Result<()> {
    let mut input = BufReader::new(open(socket, &Request::Inbox { session, after }).await?);
    let mut out = tokio::io::stdout();
    let mut ready = false;
    let mut cursor = after;
    loop {
        let reply = read_reply(&mut input)
            .await?
            .context("daemon closed mailbox stream")?;
        match &reply {
            Reply::InboxReady {
                session: target,
                after: cut,
            } if !ready && *target == session && *cut == after => {
                ready = true;
                if follow {
                    write_reply(&mut out, &reply).await?;
                }
            }
            Reply::Delivery { message } if ready => {
                ensure!(
                    message.to == session && cursor.checked_add(1) == Some(message.sequence),
                    "misaddressed or out-of-order mailbox delivery"
                );
                cursor = message.sequence;
                if helper.is_none_or(|id| {
                    message.from == id && matches!(&message.body, MailBody::Report { .. })
                }) {
                    write_reply(&mut out, &reply).await?;
                    if !follow {
                        return Ok(());
                    }
                }
            }
            Reply::InboxClosed { session: target } if ready && *target == session => {
                ensure!(
                    follow,
                    "session {session} closed before a matching delivery"
                );
                write_reply(&mut out, &reply).await?;
                return Ok(());
            }
            Reply::Error { code, message } => bail!("{code}: {message}"),
            _ => bail!("unexpected daemon reply on mailbox stream"),
        }
    }
}
