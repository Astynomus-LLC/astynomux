//! Session discovery, addressed controls and live pane views over the local daemon protocol.
//! Starting the daemon is explicit; dropping a client only releases its connections.

pub mod browser_tools;
mod connection;
mod control;
mod conversation_stream;
mod feed;
mod launch;
mod pane;
#[cfg(test)]
mod test_socket;
mod tree_stream;

pub use astynomux_core::{
    Axis, Layout, PaneId, Rect, Size,
    agent::{AgentEvent, AgentState, Confidence},
    config::SettlingRules,
    conversation,
    protocol::{
        ForegroundInfo, GRAPHIC_CELL_HEIGHT, GRAPHIC_CELL_WIDTH, GraphicImage, Input, Key,
        MAX_IMAGE_DIMENSION, Marks, Paint, PaneMode, Placement, PullRequestLink, Row, Run,
        SessionDetails, SessionInfo, Settlement, SettlementUndo, Style,
    },
    surface,
};
pub use connection::DaemonClient;
pub use conversation_stream::{ConversationCut, ConversationView};
pub use feed::*;
pub use launch::ensure_daemon;
pub use pane::{Grid, PaneView};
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
