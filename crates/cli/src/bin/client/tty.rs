use std::io;
use terminal_size::{Height, Width, terminal_size_of};

pub(super) fn size() -> Option<(u16, u16)> {
    let (Width(cols), Height(rows)) =
        terminal_size_of(io::stdout()).or_else(|| terminal_size_of(io::stdin()))?;
    Some((cols, rows))
}

pub(super) fn pane_size() -> Option<(u16, u16)> {
    size().filter(|&(cols, rows)| astynomux_core::Size::for_pane(cols, rows).is_ok())
}

pub(super) use platform::Stop;

#[cfg(unix)]
mod platform {
    use super::*;
    use tokio::signal::unix::{Signal, SignalKind, signal};

    pub(crate) struct Stop {
        int: Signal,
        term: Signal,
        hup: Signal,
        quit: Signal,
    }

    impl Stop {
        pub(crate) fn new() -> io::Result<Self> {
            Ok(Self {
                int: signal(SignalKind::interrupt())?,
                term: signal(SignalKind::terminate())?,
                hup: signal(SignalKind::hangup())?,
                quit: signal(SignalKind::quit())?,
            })
        }

        pub(crate) async fn wait(&mut self) {
            tokio::select! {
                _ = self.int.recv() => (),
                _ = self.term.recv() => (),
                _ = self.hup.recv() => (),
                _ = self.quit.recv() => (),
            }
        }
    }
}

#[cfg(windows)]
mod platform {
    use super::*;
    use tokio::signal::windows::{self, CtrlBreak, CtrlC, CtrlClose, CtrlShutdown};

    pub(crate) struct Stop(CtrlC, CtrlBreak, CtrlClose, CtrlShutdown);

    impl Stop {
        pub(crate) fn new() -> io::Result<Self> {
            Ok(Self(
                windows::ctrl_c()?,
                windows::ctrl_break()?,
                windows::ctrl_close()?,
                windows::ctrl_shutdown()?,
            ))
        }

        pub(crate) async fn wait(&mut self) {
            tokio::select! {
                _ = self.0.recv() => (),
                _ = self.1.recv() => (),
                _ = self.2.recv() => (),
                _ = self.3.recv() => (),
            }
        }
    }
}
