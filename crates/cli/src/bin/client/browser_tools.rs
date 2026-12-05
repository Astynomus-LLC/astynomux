use std::{ffi::OsString, path::Path};

use anyhow::{Context, Result, bail, ensure};
use astynomux_client::browser_tools::{Command, request};
use astynomux_core::{CONTROL_SOCKET_ENV, SESSION_ENV};

const USAGE: &str = "\
Usage: astynomux-cli browser GRANT read
       astynomux-cli browser GRANT reload
       astynomux-cli browser GRANT navigate PATH-OR-SAME-ORIGIN-URL

In the desktop preview, choose Share & copy. Run the copied command inside a
pane of that session. Access ends when the desktop stops sharing the preview.
Commands return a single JSON object. No --config or session selector.";

pub(super) async fn run(mut args: impl Iterator<Item = OsString>) -> Result<()> {
    let key = super::text(args.next().context(USAGE)?)?;
    if key == "--help" || key == "-h" {
        ensure!(args.next().is_none(), "{USAGE}");
        println!("{USAGE}");
        return Ok(());
    }
    let command = match super::text(args.next().context(USAGE)?)?.as_str() {
        "read" => Command::Read,
        "reload" => Command::Reload,
        "navigate" => Command::Navigate {
            target: super::text(args.next().context(USAGE)?)?,
        },
        _ => bail!("{USAGE}"),
    };
    ensure!(args.next().is_none(), "{USAGE}");
    let session = std::env::var(SESSION_ENV)
        .ok()
        .context("browser requires ASTYNOMUX_SESSION from a daemon-launched pane")?
        .parse()
        .context("invalid inherited session ID")?;
    let socket = std::env::var_os(CONTROL_SOCKET_ENV)
        .filter(|p| !p.is_empty())
        .context("browser requires ASTYNOMUX_CONTROL_SOCKET from a daemon-launched pane")?;
    let value = request(Path::new(&socket), session, &key, command).await?;
    println!("{value}");
    Ok(())
}
