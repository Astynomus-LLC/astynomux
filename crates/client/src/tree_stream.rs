use std::{fmt, sync::Arc};

use anyhow::{Context, Result, ensure};
use astynomux_core::protocol::{ProtocolError, Reply, Request, TreeChange};
use tokio::{sync::watch, time};

use crate::{
    DaemonClient,
    connection::{RECONNECT_DELAY, peer_error, receive, recoverable},
    surface::{UiTree, ViewportHint},
};

/// The tree subscription is independent of the terminal row attachment.
#[derive(Debug)]
pub enum TreeView {
    Connecting,
    Ready(TreeCut),
    Unavailable(String),
    Ended,
}

/// Complete materialization; receivers may skip revisions. Keep watch borrows
/// short and retain individual node Arcs, not the entire tree, for later use.
#[derive(Debug)]
pub struct TreeCut {
    /// Local to one watch. Every fresh snapshot starts a new generation.
    pub generation: u64,
    /// Pane tree revision, independent of the terminal row revision.
    pub revision: u64,
    /// None selects rows, including when no surface has ever been shown.
    pub tree: Option<UiTree>,
    /// Only for this (generation, revision); never replay across cuts.
    pub hints: Vec<ViewportHint>,
}

impl TreeCut {
    /// Unlike initial rows, handback remains recognizable if a viewer missed
    /// the preceding show, or first subscribed after the tree closed.
    pub fn handed_back(&self) -> bool {
        self.tree.is_none() && self.revision != 0
    }

    fn apply(&mut self, revision: u64, change: TreeChange) -> Result<()> {
        ensure!(
            self.revision.checked_add(1) == Some(revision),
            "noncontiguous tree revision: {} followed by {revision}",
            self.revision
        );
        self.hints = match change {
            TreeChange::Rows => {
                self.tree = None;
                Vec::new()
            }
            TreeChange::Show { tree } => {
                self.tree = Some(tree);
                Vec::new()
            }
            TreeChange::Patch { patch } => {
                let tree = self
                    .tree
                    .as_mut()
                    .context("tree patch while showing rows")?;
                ensure!(patch.id == tree.id, "patch for another tree");
                // Replace whole changed nodes, including their ordered children.
                // Leave all other entries and their allocations in place.
                for (id, node) in patch.upsert {
                    tree.nodes.insert(id, node);
                }
                for id in patch.remove {
                    tree.nodes.remove(&id);
                }
                tree.focus = patch.focus;
                tree.suspended = patch.suspended;
                patch.hints
            }
        };
        self.revision = revision;
        Ok(())
    }
}

#[derive(Debug)]
struct InvalidStream;

impl fmt::Display for InvalidStream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("invalid tree stream")
    }
}

impl DaemonClient {
    /// Watch exactly this pane. Disconnect, lag, or a malformed stream drops
    /// the entire cut before a fresh subscription. As with row attachments,
    /// three malformed streams terminate the watch. Ended and explicit peer
    /// rejection (other than lag) never rebind. Dropping all receivers cancels
    /// an in-flight read or reconnect and closes only this subscription.
    pub async fn watch_tree(
        &self,
        session: u64,
        pane: u64,
        updates: &watch::Sender<TreeView>,
    ) -> Result<()> {
        updates.send_if_modified(|view| {
            if matches!(view, TreeView::Connecting) {
                return false;
            }
            *view = TreeView::Connecting;
            true
        });
        let follow = async {
            let mut generation = 0;
            let mut invalid_streams = 0;
            loop {
                let error = match self
                    .follow_tree((session, pane), updates, &mut generation)
                    .await
                {
                    Ok(()) => return Ok(()),
                    Err(e) => e.context(format!("watch tree session {session} pane {pane}")),
                };
                let retry = if recoverable(&error) || peer_error(&error, "event_lagged") {
                    true
                } else if error.is::<InvalidStream>()
                    || error
                        .downcast_ref::<ProtocolError>()
                        .is_some_and(|e| e.code == "invalid_message")
                {
                    invalid_streams += 1;
                    invalid_streams < 3
                } else {
                    false
                };
                let reason = format!("{error:#}");
                updates.send_if_modified(|view| {
                    if matches!(view, TreeView::Unavailable(old) if *old == reason) {
                        return false;
                    }
                    *view = TreeView::Unavailable(reason);
                    true
                });
                if !retry {
                    return Err(error);
                }
                time::sleep(RECONNECT_DELAY).await;
            }
        };
        tokio::select! {
            biased;
            _ = updates.closed() => Ok(()),
            result = follow => result,
        }
    }

    async fn follow_tree(
        &self,
        target: (u64, u64),
        updates: &watch::Sender<TreeView>,
        generation: &mut u64,
    ) -> Result<()> {
        let (mut reader, mut reply) = self
            .open(Request::SubscribeTree {
                session: target.0,
                pane: Some(target.1),
            })
            .await?;
        let mut first = true;
        loop {
            match reply {
                Reply::TreeSnapshot {
                    session,
                    pane,
                    revision,
                    tree,
                } if first && (session, pane) == target => {
                    *generation += 1;
                    updates.send_replace(TreeView::Ready(TreeCut {
                        generation: *generation,
                        revision,
                        tree,
                        hints: Vec::new(),
                    }));
                    first = false;
                }
                Reply::TreeUpdate {
                    session,
                    pane,
                    revision,
                    change,
                } if !first && (session, pane) == target => {
                    let change =
                        Arc::into_inner(change).expect("the socket decoder owns its change");
                    let mut result = Ok(());
                    updates.send_if_modified(|view| {
                        let TreeView::Ready(cut) = view else {
                            unreachable!("watch owns the current cut")
                        };
                        result = cut.apply(revision, change);
                        result.is_ok()
                    });
                    result.context(InvalidStream)?;
                }
                Reply::Ended => {
                    updates.send_replace(TreeView::Ended);
                    return Ok(());
                }
                _ => {
                    let expected = if first { "snapshot" } else { "update" };
                    return Err(
                        anyhow::anyhow!("expected an addressed tree {expected} or ended")
                            .context(InvalidStream),
                    );
                }
            }
            reply = receive(&mut reader).await?;
        }
    }
}

#[cfg(test)]
mod tests;
