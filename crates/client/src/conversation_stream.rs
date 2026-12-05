use std::{collections::HashMap, fmt, sync::Arc};

use anyhow::{Context, Result, bail, ensure};
use astynomux_core::protocol::{ProtocolError, Reply, Request};
use tokio::{sync::watch, time};

use crate::{
    DaemonClient,
    connection::{RECONNECT_DELAY, peer_error, receive, recoverable},
    conversation::{ConversationControls, ConversationItem, ConversationUpdate},
};

#[derive(Debug)]
pub enum ConversationView {
    Connecting,
    Ready(ConversationCut),
    Unavailable(String),
    Ended,
}

/// A complete, ordered view. Borrow only for synchronous reads; retain individual
/// item Arcs if they are needed after releasing the watch lock.
#[derive(Debug)]
pub struct ConversationCut {
    /// Local to the watcher. Every fresh snapshot starts a new generation,
    /// even if its revision happens to match the last connection's revision.
    pub generation: u64,
    pub revision: u64,
    /// None on a pre-1.6 peer. A controls update does not change the content revision.
    pub controls: Option<Arc<ConversationControls>>,
    items: Vec<Arc<ConversationItem>>,
    positions: HashMap<u64, usize>,
    last_changed: Option<usize>,
}

impl ConversationCut {
    pub fn items(&self) -> &[Arc<ConversationItem>] {
        &self.items
    }

    /// Changed position relative to the preceding revision in this generation.
    /// None for snapshots. A receiver that skipped revisions needs the full cut.
    pub fn last_changed_index(&self) -> Option<usize> {
        self.last_changed
    }

    fn snapshot(
        generation: u64,
        revision: u64,
        items: Vec<Arc<ConversationItem>>,
        controls: Option<Arc<ConversationControls>>,
    ) -> Result<Self> {
        let mut positions = HashMap::with_capacity(items.len());
        for (index, item) in items.iter().enumerate() {
            ensure!(item.id() != 0, "zero conversation item ID");
            ensure!(
                positions.insert(item.id(), index).is_none(),
                "duplicate conversation item ID {}",
                item.id()
            );
        }
        Ok(Self {
            generation,
            revision,
            controls,
            items,
            positions,
            last_changed: None,
        })
    }

    fn apply(&mut self, revision: u64, change: ConversationUpdate) -> Result<()> {
        ensure!(
            self.revision.checked_add(1) == Some(revision),
            "noncontiguous conversation revision: {} followed by {revision}",
            self.revision
        );
        let pos = match change {
            ConversationUpdate::Put { item } => {
                ensure!(item.id() != 0, "zero conversation item ID");
                let pos = *self.positions.entry(item.id()).or_insert(self.items.len());
                if pos == self.items.len() {
                    self.items.push(item);
                } else {
                    self.items[pos] = item;
                }
                pos
            }
            ConversationUpdate::AppendText { id, text } => {
                let &pos = self
                    .positions
                    .get(&id)
                    .context("append_text on unknown item")?;
                let ConversationItem::Message { text: body, .. } =
                    Arc::make_mut(&mut self.items[pos])
                else {
                    bail!("append_text must target a message");
                };
                if body.is_empty() {
                    *body = text;
                } else {
                    body.push_str(&text);
                }
                pos
            }
        };
        self.last_changed = Some(pos);
        self.revision = revision;
        Ok(())
    }
}

#[derive(Debug)]
struct InvalidStream;

impl fmt::Display for InvalidStream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("invalid conversation stream")
    }
}

impl DaemonClient {
    /// Subscribe to exactly one pane, never its session's current focus. Transport
    /// loss, lag and invalid deltas discard the cut before retrying. Like terminal
    /// attachments, three malformed streams terminate the watch; explicit daemon
    /// rejection (other than lag) and `ended` never rebind. Dropping all receivers
    /// cancels the socket, including during a partial read or reconnect backoff.
    pub async fn watch_conversation(
        &self,
        session: u64,
        pane: u64,
        updates: &watch::Sender<ConversationView>,
    ) -> Result<()> {
        updates.send_if_modified(|view| {
            if matches!(view, ConversationView::Connecting) {
                return false;
            }
            *view = ConversationView::Connecting;
            true
        });
        let follow = async {
            let mut generation = 0;
            let mut invalid_streams = 0;
            loop {
                let error = match self
                    .follow_conversation((session, pane), updates, &mut generation)
                    .await
                {
                    Ok(()) => return Ok(()),
                    Err(e) => {
                        e.context(format!("watch conversation session {session} pane {pane}"))
                    }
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
                    if matches!(view, ConversationView::Unavailable(old) if *old == reason) {
                        return false;
                    }
                    *view = ConversationView::Unavailable(reason);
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

    async fn follow_conversation(
        &self,
        target: (u64, u64),
        updates: &watch::Sender<ConversationView>,
        generation: &mut u64,
    ) -> Result<()> {
        let (mut reader, reply) = self
            .open(Request::SubscribeConversation {
                session: target.0,
                pane: Some(target.1),
                controls: true,
            })
            .await?;
        match reply {
            Reply::ConversationSnapshot {
                session,
                pane,
                revision,
                items,
                controls,
            } if (session, pane) == target => {
                let cut = ConversationCut::snapshot(*generation + 1, revision, items, controls)
                    .context(InvalidStream)?;
                *generation = cut.generation;
                updates.send_replace(ConversationView::Ready(cut));
            }
            Reply::Ended => {
                updates.send_replace(ConversationView::Ended);
                return Ok(());
            }
            _ => {
                return Err(
                    anyhow::anyhow!("expected an addressed conversation snapshot")
                        .context(InvalidStream),
                );
            }
        }
        loop {
            match receive(&mut reader).await? {
                Reply::ConversationUpdate {
                    session,
                    pane,
                    revision,
                    change,
                } if (session, pane) == target => {
                    let mut result = Ok(());
                    updates.send_if_modified(|view| {
                        let ConversationView::Ready(cut) = view else {
                            unreachable!("watch owns the current cut")
                        };
                        result = cut.apply(revision, Arc::unwrap_or_clone(change));
                        result.is_ok()
                    });
                    result.context(InvalidStream)?;
                }
                Reply::ConversationControls {
                    session,
                    pane,
                    controls,
                } if (session, pane) == target => {
                    updates.send_modify(|view| {
                        let ConversationView::Ready(cut) = view else {
                            unreachable!("watch owns the current cut")
                        };
                        cut.controls = Some(controls);
                    });
                }
                Reply::Ended => {
                    updates.send_replace(ConversationView::Ended);
                    return Ok(());
                }
                _ => {
                    return Err(anyhow::anyhow!(
                        "expected an addressed conversation update or ended"
                    )
                    .context(InvalidStream));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
