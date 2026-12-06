//! Session discovery, addressed controls and live pane views over the daemon protocol.
//! Starting the daemon is explicit; dropping a client only releases its connections.

pub mod browser_tools;
mod connection;
mod control;
mod conversation_stream;
mod feed;
pub mod keys;
mod launch;
mod pane;
mod relay;
mod ssh;
#[cfg(test)]
mod test_socket;
pub mod theme;
mod tree_stream;

pub use astynomux_core::{
    Axis, Layout, PaneId, Rect, Size,
    agent::{AgentEvent, AgentState, Confidence},
    config::SettlingRules,
    conversation,
    protocol::{
        ForegroundInfo, GRAPHIC_CELL_HEIGHT, GRAPHIC_CELL_WIDTH, GraphicImage, Input, Key,
        MAX_IMAGE_DIMENSION, Marks, Paint, PaneMode, Placement, PullRequestLink, Row, Run,
        SessionDetails, SessionInfo, Settlement, SettlementUndo, Style, VERSION, Version,
    },
    surface,
};
pub use connection::{DaemonClient, RecoveryStatus, WatchView};
pub use conversation_stream::{ConversationCut, ConversationView};
pub use feed::*;
pub use launch::{
    CoreManagement, GracefulStopTimedOut, LocalCoreStatus, RestartMode, bundled_core_version,
    ensure_daemon, inspect_local_core, next_core_release, restart_local_core,
};
pub use pane::{Grid, PaneView};
pub use relay::{PreparedRotation, RelayHost, connect_relay, prepare_rotation, serve_relay};
pub use ssh::{SshChallenge, SshConnection, SshHost, connect_ssh};
pub use tree_stream::{TreeCut, TreeView};

#[cfg(test)]
fn socket_test_dir() -> std::io::Result<tempfile::TempDir> {
    let mut dir = tempfile::Builder::new();
    dir.prefix("ax-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // Short enough for sockaddr_un, private even under a group-writable umask.
        dir.permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir_in("/tmp")
    }
    #[cfg(windows)]
    dir.tempdir()
}
