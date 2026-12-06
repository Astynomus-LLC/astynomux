//! Relaunch only the desktop. Daemon replacement is a separate, explicitly
//! authorized operation and must have finished before calling this code.
use std::{
    io::{self, Read},
    path::{Path, PathBuf},
    process::{ChildStdin, Command, Stdio},
    sync::OnceLock,
};

use anyhow::{Context as _, Result, ensure};
use astynomux_updates::{Product, rollback, selected_binary};
use gpui::Context;

use crate::SessionWindow;

const VERSION: &str = env!("CARGO_PKG_VERSION");
pub(super) const WAIT: &str = "--wait-for-desktop-exit";
// Held until process exit, not just window close: plugin workers may still
// own the catalog lock while GPUI saves state and tears the old window down.
static HANDOFF: OnceLock<ChildStdin> = OnceLock::new();

pub(super) fn wait_for_exit() -> Result<()> {
    let mut byte = [0_u8];
    ensure!(
        io::stdin().lock().read(&mut byte)? == 0,
        "unexpected desktop handoff data"
    );
    Ok(())
}

fn command(path: &Path, config: Option<&Path>) -> Command {
    let mut cmd = Command::new(path);
    if let Some(config) = config {
        cmd.arg("--config").arg(config);
    }
    cmd
}

pub(super) fn redirect(config_dir: &Path, config: Option<&Path>) -> Result<bool> {
    let Some(next) = selected_binary(config_dir, Product::Desktop, VERSION)? else {
        return Ok(false);
    };
    command(&next, config)
        .spawn()
        .map_err(|e| undo_failed_launch(config_dir, &next, e))?;
    Ok(true)
}

fn undo_failed_launch(dir: &Path, selected: &Path, error: io::Error) -> anyhow::Error {
    let error = anyhow::Error::new(error).context(format!("Launching {}", selected.display()));
    match rollback(dir, Product::Desktop, selected) {
        Ok(()) => {
            error.context("Could not launch the selected desktop; restored the previous selection")
        }
        Err(e) => error.context(format!(
            "Could not restore the previous desktop selection: {e:#}"
        )),
    }
}

pub(crate) struct Prepared {
    command: Command,
    // Only installed candidates can need rollback. Never modify selection
    // when attempting to restart a plain bundled executable.
    selection: Option<(PathBuf, PathBuf)>,
}

/// Disk verification, including hashing a selected bundle, runs off the UI thread.
pub(crate) fn prepare(dir: &Path, config: Option<&Path>) -> Result<Prepared> {
    let selected = selected_binary(dir, Product::Desktop, VERSION)?;
    let mut cmd = match selected.as_ref() {
        Some(path) => command(path, config),
        None => command(
            &std::env::current_exe().context("Locating desktop executable")?,
            config,
        ),
    };
    cmd.arg(WAIT).stdin(Stdio::piped());
    Ok(Prepared {
        command: cmd,
        selection: selected.map(|p| (dir.to_owned(), p)),
    })
}

impl Prepared {
    pub(crate) fn finish(mut self, cx: &mut Context<SessionWindow>) -> Result<()> {
        ensure!(
            HANDOFF.get().is_none(),
            "Desktop restart already in progress"
        );
        let mut child = self.command.spawn().map_err(|e| match self.selection {
            Some((dir, path)) => undo_failed_launch(&dir, &path, e),
            None => anyhow::Error::new(e).context("Relaunching the desktop"),
        })?;
        HANDOFF
            .set(child.stdin.take().expect("requested a pipe"))
            .expect("desktop restart is single-threaded");
        cx.quit();
        Ok(())
    }
}
