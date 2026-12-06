#[path = "client/attach.rs"]
mod attach;
#[path = "client/browser_tools.rs"]
mod browser_tools;
#[path = "client/display.rs"]
mod display;
#[path = "client/events.rs"]
mod events;
#[path = "client/orchestration.rs"]
mod orchestration;
#[path = "client/ssh_stdio.rs"]
mod ssh_stdio;
#[path = "client/tty.rs"]
mod tty;

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, Result, bail, ensure};
use astynomux_core::config::Config;
use astynomux_core::protocol::{AcpAdapter, Input, Reply, Request, read_reply, write_request};
use astynomux_core::transport::{Stream, connect};
use astynomux_core::{Axis, Size};
use tokio::io::BufReader;

const USAGE: &str = "\
Usage: astynomux-cli [--config PATH] COMMAND

  --release-info         (print release and protocol versions as JSON)
  list
  create NAME [--repo PATH] [--adapter SOURCE] [-- PROGRAM ARG ...]
  create-acp NAME (--cwd PATH | --repo PATH) [--adapter claude|codex] [-- PROGRAM ARG ...]
  inspect ID
  settle ID | unsettle ID
  link-pr ID OWNER/REPO NUMBER
  stop-on-settle ID on|off [PANE]
  attach ID [PANE]       (Ctrl-] to detach)
  split ID horizontal|vertical [PANE] [--adapter SOURCE] [-- PROGRAM ARG ...]
  close-pane ID [PANE]
  respawn ID [PANE]
  kill ID
  send ID TEXT           (literal PTY input)
  watch                  (normalized NDJSON; Ctrl-C to close)
  handoff SOURCE NAME HARNESS TASK SUMMARY DONE [FILE ...]
  helper COORDINATOR NAME HARNESS TASK [--repo PATH]
  message FROM TO TEXT   (addressed mail, not PTY input)
  inbox SESSION [AFTER]  (replay then follow)
  receive SESSION [AFTER]
  wait-report COORDINATOR HELPER [AFTER]
  schedules
  ssh-stdio              (SSH exec bridge; protocol bytes on stdin/stdout)
  relay-keygen OWN.spki  (generate in the OS keychain; export only the public key)
  relay-serve HOST:PORT OWN.spki PEER.spki  (outbound bridge to this daemon)

Inside a pane, `self` stands for its session ID.
  browser GRANT read|reload|navigate [PATH-OR-SAME-ORIGIN-URL]  (shared preview; browser --help)
Inside a helper: start-task, report TEXT.
Native ingress: hook (one JSON object), ingest (NDJSON stdin), follow FILE (new log appends).
Harnesses/native sources: claude, codex, pi (omp), opencode. Omit --adapter on create/split for screen detection.";

async fn open(socket: &Path, request: &Request) -> Result<Stream> {
    let mut stream = connect(socket)
        .await
        .with_context(|| format!("connecting to {}", socket.display()))?;
    write_request(&mut stream, request).await?;
    Ok(stream)
}

async fn control(socket: &Path, request: &Request) -> Result<Reply> {
    let mut reader = BufReader::new(open(socket, request).await?);
    match read_reply(&mut reader)
        .await?
        .context("daemon closed without replying")?
    {
        Reply::Error { code, message } => bail!("{code}: {message}"),
        reply => Ok(reply),
    }
}

async fn control_ok(socket: &Path, request: &Request) -> Result<()> {
    ensure!(
        matches!(control(socket, request).await?, Reply::Ok),
        "expected an OK reply from daemon"
    );
    Ok(())
}

fn text(arg: OsString) -> Result<String> {
    arg.into_string()
        .map_err(|_| anyhow::anyhow!("wire command arguments must be valid UTF-8"))
}

fn session(arg: Option<OsString>) -> Result<u64> {
    let arg = text(arg.context(USAGE)?)?;
    if arg == "self" {
        std::env::var(astynomux_core::SESSION_ENV)
            .context("`self` requires a daemon-launched pane")?
            .parse()
            .context("invalid inherited session ID")
    } else {
        arg.parse().context("expected a numeric session ID or self")
    }
}

fn pane(arg: Option<OsString>) -> Result<Option<u64>> {
    arg.map(|a| text(a)?.parse().context("expected a numeric pane ID"))
        .transpose()
}

fn argv(mut args: impl Iterator<Item = OsString>) -> Result<Vec<String>> {
    if let Some(separator) = args.next() {
        ensure!(separator == "--", "{USAGE}");
        let program = args.next().context("missing program after --")?;
        std::iter::once(program).chain(args).map(text).collect()
    } else {
        Ok(Vec::new())
    }
}

async fn require_agent_api(socket: &Path, adapter: Option<&str>) -> Result<()> {
    if let Some(adapter) = adapter {
        ensure!(
            astynomux_core::agent::native(adapter).is_some(),
            "unknown native adapter: {adapter:?}"
        );
        // A 1.1 peer ignores optional fields on create/split. Probe a read-only
        // 1.2 operation before asking it to launch a native-observed child.
        ensure!(
            matches!(
                control(socket, &Request::Subscribe).await?,
                Reply::Subscribed { .. }
            ),
            "daemon does not support agent observation"
        );
    }
    Ok(())
}

#[tokio::main(flavor = "current_thread")]
async fn run() -> Result<()> {
    let mut args = std::env::args_os().skip(1).peekable();
    if args.next_if(|s| s == "--release-info").is_some() {
        ensure!(args.next().is_none(), "{USAGE}");
        let protocol = astynomux_core::protocol::VERSION;
        println!(
            "{}",
            serde_json::json!({
                "version": env!("CARGO_PKG_VERSION"),
                "protocol_major": protocol.major,
                "protocol_minor": protocol.minor,
            })
        );
        return Ok(());
    }
    let config = if args.next_if(|s| s == "--config").is_some() {
        Some(PathBuf::from(
            args.next().context("--config requires a path")?,
        ))
    } else {
        None
    };
    let command = text(args.next().context(USAGE)?)?;
    if command == "--help" || command == "-h" {
        println!("{USAGE}");
        return Ok(());
    }
    if command == "browser" {
        ensure!(
            config.is_none(),
            "browser uses the pane's inherited socket and session, not --config"
        );
        return browser_tools::run(args).await;
    }
    if matches!(command.as_str(), "hook" | "ingest" | "follow") {
        ensure!(
            config.is_none(),
            "native ingress uses the pane's inherited socket, not --config"
        );
        return events::ingress(&command, args).await;
    }
    if matches!(command.as_str(), "start-task" | "report") {
        ensure!(
            config.is_none(),
            "a helper reports on its inherited generation, not --config"
        );
        return orchestration::helper_ingress(&command, args).await;
    }
    if command == "relay-keygen" {
        let path = PathBuf::from(args.next().context(USAGE)?);
        ensure!(args.next().is_none(), "{USAGE}");
        let fp = astynomux_client::keys::generate()?;
        if let Err(error) = astynomux_client::keys::export_public(&fp, &path) {
            astynomux_client::keys::remove(&fp).context("could not remove unexported identity")?;
            return Err(error);
        }
        println!("{fp}");
        return Ok(());
    }
    let socket = match (
        config.as_deref(),
        std::env::var_os(astynomux_core::CONTROL_SOCKET_ENV),
    ) {
        (None, Some(socket)) => PathBuf::from(socket),
        (path, _) => Config::load(path)?.socket_path,
    };
    match command.as_str() {
        "relay-serve" => {
            let address = text(args.next().context(USAGE)?)?;
            let own = PathBuf::from(args.next().context(USAGE)?);
            let peer = PathBuf::from(args.next().context(USAGE)?);
            ensure!(args.next().is_none(), "{USAGE}");
            astynomux_client::serve_relay(&address, &own, &peer, &socket).await?;
        }
        "ssh-stdio" => {
            ensure!(args.next().is_none(), "{USAGE}");
            ssh_stdio::bridge(&socket).await?;
        }
        "watch" => {
            ensure!(args.next().is_none(), "{USAGE}");
            events::watch(&socket).await?;
        }
        "list" => {
            ensure!(args.next().is_none(), "{USAGE}");
            let Reply::Sessions { sessions } = control(&socket, &Request::List).await? else {
                bail!("expected a session list from daemon");
            };
            for info in sessions {
                let state = if info.settlement.settled_at_ms.is_some() {
                    "settled"
                } else {
                    match info.running {
                        Some(true) => "running",
                        Some(false) => "stopped",
                        None => "unknown",
                    }
                };
                println!("{}\t{}\t{state}", info.id, info.name);
            }
        }
        "create" => {
            let name = text(args.next().context(USAGE)?)?;
            let mut repo = None;
            let mut adapter = None;
            while let Some(flag) = args.next_if(|s| s == "--repo" || s == "--adapter") {
                let value = args.next().context(USAGE)?;
                if flag == "--repo" {
                    ensure!(repo.is_none(), "duplicate --repo");
                    repo = Some(std::path::absolute(value)?);
                } else {
                    ensure!(adapter.is_none(), "duplicate --adapter");
                    adapter = Some(text(value)?);
                }
            }
            let command = argv(args)?;
            require_agent_api(&socket, adapter.as_deref()).await?;
            let default = Size::default();
            let (cols, rows) = tty::pane_size().unwrap_or((default.cols(), default.rows()));
            let req = Request::Create {
                name,
                repo,
                adapter,
                tsp: false,
                command,
                cols,
                rows,
            };
            let Reply::Created { session } = control(&socket, &req).await? else {
                bail!("expected a created session from daemon");
            };
            println!("{}", session.id);
        }
        "create-acp" => {
            let name = text(args.next().context(USAGE)?)?;
            let mut cwd = None;
            let mut repo = None;
            let mut adapter = None;
            while let Some(flag) =
                args.next_if(|s| s == "--cwd" || s == "--repo" || s == "--adapter")
            {
                let value = args.next().context(USAGE)?;
                if flag == "--adapter" {
                    ensure!(adapter.is_none(), "duplicate --adapter");
                    adapter = Some(match value.to_str() {
                        Some("claude") => AcpAdapter::Claude,
                        Some("codex") => AcpAdapter::Codex,
                        _ => bail!("expected ACP adapter claude or codex"),
                    });
                } else {
                    ensure!(
                        cwd.is_none() && repo.is_none(),
                        "choose one of --cwd and --repo"
                    );
                    let path = Some(std::path::absolute(value)?);
                    if flag == "--cwd" {
                        cwd = path;
                    } else {
                        repo = path;
                    }
                }
            }
            ensure!(cwd.is_some() || repo.is_some(), "expected --cwd or --repo");
            let command = argv(args)?;
            let req = match adapter {
                Some(adapter) => Request::CreateAcpAdapter {
                    name,
                    cwd,
                    repo,
                    adapter,
                    command,
                },
                None => Request::CreateAcp {
                    name,
                    cwd,
                    repo,
                    command,
                },
            };
            let Reply::Created { session } = control(&socket, &req).await? else {
                bail!("expected a created conversation from daemon");
            };
            println!("{}", session.id);
        }
        "inspect" => {
            let id = session(args.next())?;
            ensure!(args.next().is_none(), "{USAGE}");
            let Reply::Session { session } =
                control(&socket, &Request::Inspect { session: id }).await?
            else {
                bail!("expected session details from daemon");
            };
            println!("{}", serde_json::to_string_pretty(&session)?);
        }
        "settle" | "unsettle" => {
            let session = session(args.next())?;
            ensure!(args.next().is_none(), "{USAGE}");
            control_ok(
                &socket,
                &Request::SetSettled {
                    session,
                    settled: command == "settle",
                },
            )
            .await?;
        }
        "link-pr" => {
            let session = session(args.next())?;
            let repository = text(args.next().context(USAGE)?)?;
            let number = text(args.next().context(USAGE)?)?.parse()?;
            ensure!(args.next().is_none(), "{USAGE}");
            control_ok(
                &socket,
                &Request::LinkPullRequest {
                    session,
                    link: astynomux_core::protocol::PullRequestLink { repository, number },
                },
            )
            .await?;
        }
        "stop-on-settle" => {
            let session = session(args.next())?;
            let enabled = match text(args.next().context(USAGE)?)?.as_str() {
                "on" => true,
                "off" => false,
                _ => bail!("{USAGE}"),
            };
            let pane = pane(args.next())?;
            ensure!(args.next().is_none(), "{USAGE}");
            control_ok(
                &socket,
                &Request::SetStopOnSettle {
                    session,
                    pane,
                    enabled,
                },
            )
            .await?;
        }
        "split" => {
            let session = session(args.next())?;
            let axis = match text(args.next().context(USAGE)?)?.as_str() {
                "horizontal" => Axis::Horizontal,
                "vertical" => Axis::Vertical,
                _ => bail!("{USAGE}"),
            };
            let pane = pane(args.next_if(|s| s != "--" && s != "--adapter"))?;
            let adapter = if args.next_if(|s| s == "--adapter").is_some() {
                Some(text(args.next().context("--adapter requires a source")?)?)
            } else {
                None
            };
            let command = argv(args)?;
            require_agent_api(&socket, adapter.as_deref()).await?;
            let Reply::Created { session } = control(
                &socket,
                &Request::Split {
                    session,
                    pane,
                    axis,
                    adapter,
                    tsp: false,
                    command,
                },
            )
            .await?
            else {
                bail!("expected a split session from daemon");
            };
            println!("{}", session.pane);
        }
        "attach" | "respawn" | "close-pane" => {
            let session = session(args.next())?;
            let pane = pane(args.next())?;
            ensure!(args.next().is_none(), "{USAGE}");
            match command.as_str() {
                "attach" => attach::run(&socket, session, pane).await?,
                "respawn" => control_ok(&socket, &Request::Respawn { session, pane }).await?,
                _ => control_ok(&socket, &Request::ClosePane { session, pane }).await?,
            }
        }
        "kill" | "send" => {
            let session = session(args.next())?;
            if command == "send" {
                let text = text(args.next().context(USAGE)?)?;
                ensure!(args.next().is_none(), "{USAGE}");
                control_ok(
                    &socket,
                    &Request::Input {
                        session,
                        pane: None,
                        input: Input::Text { text },
                    },
                )
                .await?;
            } else {
                ensure!(args.next().is_none(), "{USAGE}");
                control_ok(&socket, &Request::Kill { session }).await?;
            }
        }
        _ => orchestration::run(&command, &socket, args).await?,
    }
    Ok(())
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("astynomux-cli: {error:#}");
            ExitCode::FAILURE
        }
    }
}
