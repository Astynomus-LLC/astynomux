use std::{collections::BTreeMap, mem, sync::Arc, time::Duration};

use astynomux_client::{AgentChange, AgentEvent, DaemonClient, RunningPane, Subscription};
use serde_json::{Value, json};
use tokio::sync::mpsc;

pub(super) enum Frame {
    Snapshot(Vec<Arc<AgentEvent>>),
    Change(AgentChange),
    Disconnected(String),
}

/// The paint-oriented SessionView is a watch channel: diffing two paints would
/// lose fast transitions. Read the ordered 1.2 stream directly, with backpressure.
/// Cancellation drops the entire subscription, never a partially read record.
pub(super) async fn follow(client: DaemonClient, frames: mpsc::Sender<Frame>) {
    loop {
        let run = async {
            let mut sub = client.subscribe().await?;
            if frames
                .send(Frame::Snapshot(mem::take(&mut sub.states)))
                .await
                .is_err()
            {
                return Ok(());
            }
            loop {
                let change = sub.next_change().await?;
                if frames.send(Frame::Change(change)).await.is_err() {
                    return Ok(());
                }
            }
        }
        .await;
        let Err(error) = run else { return };
        let retry = Subscription::can_resubscribe(&error);
        if frames
            .send(Frame::Disconnected(format!("{error:#}")))
            .await
            .is_err()
            || !retry
        {
            return;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

/// Independent of the ordered reducer: membership and model changes need not
/// produce a state transition. No polling unless a live guest opted in.
pub(super) async fn follow_roster(client: DaemonClient, frames: mpsc::Sender<Vec<RunningPane>>) {
    loop {
        let (rows, retry) = match client.running_panes().await {
            Ok(rows) => (rows, true),
            Err(error) => (Vec::new(), Subscription::can_resubscribe(&error)),
        };
        if frames.send(rows).await.is_err() || !retry {
            return;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

pub(super) fn roster(rows: &[RunningPane]) -> Value {
    Value::Array(
        rows.iter()
            .map(|p| {
                json!({
                    "session": p.session.to_string(), "pane": p.pane.to_string(),
                    "name": &*p.name, "agent": p.agent, "model": p.model,
                })
            })
            .collect(),
    )
}

#[derive(Default)]
pub(super) enum AgentCut {
    #[default]
    Waiting,
    Offline(String),
    Online(BTreeMap<(u64, u64), Arc<AgentEvent>>),
}

fn event(e: &AgentEvent) -> Value {
    // Keep the daemon schema, including future optional metadata. Preserve
    // *all* 64 bits at the JS boundary without leaking BigInt into JSON storage.
    let mut value =
        serde_json::to_value(e).expect("AgentEvent has an infallible JSON representation");
    value["session"] = Value::String(e.session.to_string());
    value["pane"] = Value::String(e.pane.to_string());
    value["timestamp_ms"] = Value::String(e.timestamp_ms.to_string());
    value
}

impl AgentCut {
    pub(super) fn snapshot(&self) -> Option<Value> {
        match self {
            Self::Waiting => None,
            Self::Offline(reason) => Some(json!({"type":"disconnected", "reason": reason})),
            Self::Online(states) => Some(
                json!({"type":"subscribed", "states":states.values().map(|e| event(e)).collect::<Vec<_>>() }),
            ),
        }
    }

    pub(super) fn apply(&mut self, frame: Frame) -> Option<Value> {
        match frame {
            Frame::Snapshot(states) => {
                *self = Self::Online(
                    states
                        .into_iter()
                        .map(|e| ((e.session, e.pane), e))
                        .collect(),
                );
                self.snapshot()
            }
            Frame::Disconnected(reason) => {
                if matches!(self, Self::Offline(old) if old == &reason) {
                    return None;
                }
                *self = Self::Offline(reason);
                self.snapshot()
            }
            Frame::Change(change) => {
                let Self::Online(cut) = self else { return None };
                Some(match change {
                    AgentChange::Transition(e) => {
                        let json = json!({"type":"agent_event","event":event(&e)});
                        cut.insert((e.session, e.pane), e);
                        json
                    }
                    AgentChange::Cleared { session, pane } => {
                        cut.remove(&(session, pane));
                        json!({"type":"agent_cleared","session":session.to_string(),"pane":pane.to_string()})
                    }
                })
            }
        }
    }
}
