use anyhow::{Context, Result, bail, ensure};
use astynomux_core::protocol::{Reply, Request};
use astynomux_core::surface::TreeInput;

use crate::{Axis, DaemonClient, Input, SessionDetails, SessionInfo};

impl DaemonClient {
    // One transaction per socket, including input and resize. A lost reply to
    // a mutation leaves the outcome unknown: never reconnect and replay it.
    async fn control(&self, request: Request) -> Result<Reply> {
        let (_, reply) = self.open(request).await?;
        Ok(reply)
    }

    async fn acknowledged(&self, request: Request) -> Result<()> {
        match self.control(request).await? {
            Reply::Ok => Ok(()),
            _ => bail!("expected ok from the daemon"),
        }
    }

    pub async fn inspect(&self, session: u64) -> Result<SessionDetails> {
        match self
            .control(Request::Inspect { session })
            .await
            .context("inspect session")?
        {
            Reply::Session { session: details } if details.info.id == session => Ok(details),
            _ => bail!("expected details for session {session}"),
        }
    }

    /// Start the daemon host's default shell without a worktree or native adapter.
    pub async fn create(
        &self,
        name: String,
        cols: u16,
        rows: u16,
        tsp: bool,
    ) -> Result<SessionInfo> {
        let request = Request::Create {
            name,
            repo: None,
            adapter: None,
            tsp,
            command: Vec::new(),
            cols,
            rows,
        };
        match self.control(request).await.context("create session")? {
            Reply::Created { session } => Ok(session),
            _ => bail!("expected created from the daemon"),
        }
    }

    /// Split this leaf, launching the host's default shell in its launch directory.
    pub async fn split(
        &self,
        session: u64,
        pane: u64,
        axis: Axis,
        tsp: bool,
    ) -> Result<SessionInfo> {
        let request = Request::Split {
            session,
            pane: Some(pane),
            axis,
            adapter: None,
            tsp,
            command: Vec::new(),
        };
        match self.control(request).await.context("split pane")? {
            Reply::Created { session: info } => {
                ensure!(
                    info.id == session && info.pane != pane,
                    "invalid split target in created reply"
                );
                Ok(info)
            }
            _ => bail!("expected created from the daemon"),
        }
    }

    pub async fn close_pane(&self, session: u64, pane: u64) -> Result<()> {
        self.acknowledged(Request::ClosePane {
            session,
            pane: Some(pane),
        })
        .await
        .context("close pane")
    }

    pub async fn resize(&self, session: u64, pane: u64, cols: u16, rows: u16) -> Result<()> {
        self.acknowledged(Request::Resize {
            session,
            pane: Some(pane),
            cols,
            rows,
        })
        .await
        .context("resize pane")
    }

    /// Acknowledges a delivered prompt, not completion of the agent's turn.
    pub async fn prompt(&self, session: u64, pane: u64, text: String) -> Result<()> {
        self.acknowledged(Request::Prompt {
            session,
            pane: Some(pane),
            text,
        })
        .await
        .context("send prompt")
    }

    pub async fn answer_permission(
        &self,
        session: u64,
        pane: u64,
        request_key: u64,
        option_id: String,
    ) -> Result<()> {
        self.acknowledged(Request::AnswerPermission {
            session,
            pane: Some(pane),
            request_key,
            option_id,
        })
        .await
        .context("answer permission")
    }

    /// Interrupt only the turn the user saw, never its successor.
    pub async fn cancel_turn(&self, session: u64, pane: u64, turn_id: u64) -> Result<()> {
        self.acknowledged(Request::CancelTurn {
            session,
            pane: Some(pane),
            turn_id,
        })
        .await
        .context("interrupt turn")
    }

    pub async fn set_model(&self, session: u64, pane: u64, model_id: String) -> Result<()> {
        self.acknowledged(Request::SetModel {
            session,
            pane: Some(pane),
            model_id,
        })
        .await
        .context("switch model")
    }

    /// Addressed mailbox delivery, never PTY input. The sequence acknowledges
    /// acceptance by the daemon, not that a harness has read or acted on it.
    pub async fn send_message(&self, from: u64, to: u64, text: String) -> Result<u64> {
        match self
            .control(Request::SendMessage { from, to, text })
            .await
            .context("send session message")?
        {
            Reply::Sent { sequence } if sequence > 0 => Ok(sequence),
            _ => bail!("expected a mailbox sequence from the daemon"),
        }
    }

    /// A gesture on the displayed surface. Never translate a rejection into a PTY key.
    pub async fn tree_input(
        &self,
        session: u64,
        pane: u64,
        tree_id: u64,
        node: u64,
        input: TreeInput,
    ) -> Result<()> {
        self.acknowledged(Request::TreeInput {
            session,
            pane,
            tree_id,
            node,
            input,
        })
        .await
        .context("send native gesture")
    }

    pub async fn input(&self, session: u64, pane: u64, input: Input) -> Result<()> {
        self.acknowledged(Request::Input {
            session,
            pane: Some(pane),
            input,
        })
        .await
        .context("write pane input")
    }
}
