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

    pub async fn set_settled(&self, session: u64, settled: bool) -> Result<()> {
        self.acknowledged(Request::SetSettled { session, settled })
            .await
    }

    pub async fn undo_settlement(&self, session: u64, token: u64) -> Result<()> {
        self.acknowledged(Request::UndoSettlement { session, token })
            .await
    }

    pub async fn set_pinned(&self, session: u64, pinned: bool) -> Result<()> {
        self.acknowledged(Request::SetPinned { session, pinned })
            .await
    }

    pub async fn set_auto_settle_disabled(&self, session: u64, disabled: bool) -> Result<()> {
        self.acknowledged(Request::SetAutoSettleDisabled { session, disabled })
            .await
    }

    pub async fn settling_rules(&self) -> Result<crate::SettlingRules> {
        match self.control(Request::GetSettlingRules).await? {
            Reply::SettlingRules { rules } => Ok(rules),
            _ => bail!("expected settling rules from the daemon"),
        }
    }

    pub async fn set_settling_rules(&self, rules: crate::SettlingRules) -> Result<()> {
        self.acknowledged(Request::SetSettlingRules { rules }).await
    }

    pub async fn link_pull_request(
        &self,
        session: u64,
        link: crate::PullRequestLink,
    ) -> Result<()> {
        self.acknowledged(Request::LinkPullRequest { session, link })
            .await
    }

    /// Synchronize future bare launches, without interfering with a running agent.
    /// Only an explicit unknown-variant rejection identifies a legacy daemon.
    pub async fn set_native_ui(&self, enabled: bool) -> Result<crate::DesktopPolicy> {
        let legacy = match self.acknowledged(Request::SetNativeUi { enabled }).await {
            Ok(()) => false,
            Err(e) if crate::connection::unknown_native_ui_request(&e) => true,
            Err(e) => return Err(e.context("set native UI launch policy")),
        };
        Ok(crate::DesktopPolicy {
            enabled,
            shell_tsp: enabled && legacy,
        })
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

    pub async fn close_foreground(&self, session: u64, pane: u64, launch: u64) -> Result<()> {
        self.acknowledged(Request::CloseForeground {
            session,
            pane,
            launch,
        })
        .await
        .context("return to shell")
    }

    pub async fn close_pane(&self, session: u64, pane: u64) -> Result<()> {
        self.acknowledged(Request::ClosePane {
            session,
            pane: Some(pane),
        })
        .await
        .context("close pane")
    }

    /// Never fall back to close_pane: an old peer or a lost sibling must not
    /// turn a split-tab close into deletion of the session.
    pub async fn close_split_pane(
        &self,
        session: u64,
        pane: u64,
        launch: Option<u64>,
    ) -> Result<()> {
        self.acknowledged(Request::CloseSplitPane {
            session,
            pane,
            launch,
        })
        .await
        .context("close split pane")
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
    pub async fn prompt(
        &self,
        session: u64,
        pane: u64,
        launch: Option<u64>,
        text: String,
    ) -> Result<()> {
        self.acknowledged(Request::Prompt {
            session,
            pane: Some(pane),
            launch,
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

    pub async fn set_model(
        &self,
        session: u64,
        pane: u64,
        launch: Option<u64>,
        model_id: String,
    ) -> Result<()> {
        self.acknowledged(Request::SetModel {
            session,
            pane: Some(pane),
            launch,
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

    pub async fn foreground_input(
        &self,
        session: u64,
        pane: u64,
        launch: u64,
        input: Input,
    ) -> Result<()> {
        self.acknowledged(Request::ForegroundInput {
            session,
            pane,
            launch,
            input,
        })
        .await
        .context("write foreground input")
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
