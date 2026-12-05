use std::ffi::OsString;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use astynomux_core::agent::{
    self,
    lines::{MAX_NATIVE_BYTES, NativeLines},
};
use astynomux_core::protocol::{Reply, Request, read_reply, write_reply};
use tokio::io::{AsyncReadExt, BufReader};

use super::{USAGE, control_ok, open};

pub(super) async fn watch(socket: &Path) -> Result<()> {
    let mut input = BufReader::new(open(socket, &Request::Subscribe).await?);
    let mut out = tokio::io::stdout();
    let mut first = true;
    loop {
        let reply = read_reply(&mut input)
            .await?
            .context("daemon closed event stream; resubscribe for current state")?;
        match &reply {
            Reply::Subscribed { .. } if first => first = false,
            Reply::AgentEvent { .. } | Reply::AgentCleared { .. } if !first => {}
            Reply::Error { code, message } => bail!("{code}: {message}"),
            _ => bail!("unexpected daemon reply on event stream"),
        }
        write_reply(&mut out, &reply).await?;
    }
}

pub(super) async fn ingress(command: &str, mut args: impl Iterator<Item = OsString>) -> Result<()> {
    let source =
        std::env::var(agent::ADAPTER_ENV).context("no native adapter selected for this pane")?;
    let adapter = agent::native(&source).context("unrecognized native adapter")?;
    let socket =
        PathBuf::from(std::env::var_os(agent::SOCKET_ENV).context("missing pane socket path")?);
    let run = std::env::var(agent::RUN_ENV).context("missing pane generation")?;
    if command == "follow" {
        let path = std::path::absolute(
            args.next()
                .context("follow requires an existing per-run log path")?,
        )?;
        ensure!(args.next().is_none(), "{USAGE}");
        return control_ok(&socket, &Request::FollowLog { run, path }).await;
    }
    ensure!(args.next().is_none(), "{USAGE}");
    let submit = async |value| -> Result<()> {
        if let Some(observation) = adapter.observe(&value) {
            control_ok(
                &socket,
                &Request::Observe {
                    run: run.clone(),
                    observation,
                },
            )
            .await?;
        }
        Ok(())
    };
    if command == "hook" {
        let mut bytes = Vec::new();
        tokio::io::stdin()
            .take(MAX_NATIVE_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
            .await?;
        ensure!(
            bytes.len() <= MAX_NATIVE_BYTES,
            "native hook exceeds 16 MiB"
        );
        submit(agent::lines::native_object(&bytes)?).await
    } else {
        let mut lines = NativeLines::new(BufReader::new(tokio::io::stdin()));
        while let Some(value) = lines.next_record().await? {
            submit(value).await?;
        }
        ensure!(
            !lines.has_partial(),
            "EOF before native NDJSON line terminator"
        );
        Ok(())
    }
}
