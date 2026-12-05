use std::sync::Arc;

use astynomux_client::{
    DaemonClient,
    conversation::{ConversationControls, ConversationItem, ModelState, TurnState},
};
use gpui::Context;

use super::{ConversationPane, presentation::Presentation};

pub(super) enum Command {
    Prompt { edit: u64, text: String },
    Answer { key: u64, option: String },
    Stop(u64),
    Model(String),
    Close(u64),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    Prompt(u64),
    Answer(u64),
    Stop(u64),
    Model,
    Close,
}

impl Command {
    fn draft(launch: Option<u64>, edit: u64, text: &str) -> Self {
        if let Some(id) = launch.filter(|_| matches!(text.trim(), "/quit" | "/exit")) {
            Self::Close(id)
        } else {
            Self::Prompt {
                edit,
                text: text.to_owned(),
            }
        }
    }

    fn action(&self) -> Action {
        match self {
            Self::Prompt { edit, .. } => Action::Prompt(*edit),
            Self::Answer { key, .. } => Action::Answer(*key),
            Self::Stop(turn) => Action::Stop(*turn),
            Self::Model(_) => Action::Model,
            Self::Close(_) => Action::Close,
        }
    }

    async fn run(
        self,
        client: DaemonClient,
        session: u64,
        pane: u64,
        launch: Option<u64>,
    ) -> anyhow::Result<()> {
        match self {
            Self::Prompt { text, .. } => client.prompt(session, pane, launch, text).await,
            Self::Answer { key, option } => {
                client.answer_permission(session, pane, key, option).await
            }
            Self::Stop(turn) => client.cancel_turn(session, pane, turn).await,
            Self::Model(id) => client.set_model(session, pane, launch, id).await,
            Self::Close(launch) => client.close_foreground(session, pane, launch).await,
        }
    }
}

struct Flight {
    action: Action,
    generation: u64,
    before: Arc<ConversationControls>,
    accepted: bool,
}

/// An RPC acknowledgement and the corresponding stream update can arrive in
/// either order. Don't re-enable an old control in the gap between them.
#[derive(Default)]
pub(super) struct Pending(Vec<Flight>);

impl Pending {
    pub(super) fn reconcile(
        &mut self,
        scene: &Presentation,
        controls: Option<&Arc<ConversationControls>>,
    ) {
        self.0.retain(|f| {
            if !f.accepted {
                return true;
            }
            let Some(now) = controls.filter(|_| Some(f.generation) == scene.generation()) else {
                return false;
            };
            match f.action {
                Action::Answer(key) => scene.pending_request(key).is_some(),
                Action::Stop(turn_id) => now.turn == (TurnState::Running { turn_id }),
                // Even a turn completed between paints delivers fresh control Arcs.
                Action::Model | Action::Prompt(_) => Arc::ptr_eq(now, &f.before),
                Action::Close => true, // The stream ending releases this mount.
            }
        });
    }

    pub(super) fn between_turns(&self, turn: Option<TurnState>, has_requests: bool) -> bool {
        self.0.is_empty()
            && !has_requests
            && matches!(turn, Some(TurnState::Ready | TurnState::Interrupted))
    }

    pub(super) fn stopping(&self) -> bool {
        self.0.iter().any(|f| matches!(f.action, Action::Stop(_)))
    }

    pub(super) fn can_answer(&self, turn: Option<TurnState>, key: u64) -> bool {
        !matches!(
            turn,
            None | Some(TurnState::Cancelling { .. } | TurnState::Stopped)
        ) && !self.stopping()
            && !self.0.iter().any(|f| f.action == Action::Answer(key))
    }

    pub(super) fn notice(&self) -> Option<&'static str> {
        self.0.last().map(|f| match (f.action, f.accepted) {
            (_, true) => "Accepted · awaiting conversation update…",
            (Action::Answer(_), false) => "Sending answer…",
            (Action::Model, false) => "Requesting model change…",
            (Action::Prompt(_), false) => "Sending message…",
            (Action::Stop(_), false) => "Requesting stop…",
            (Action::Close, false) => "Returning to shell…",
        })
    }
}

pub(super) fn offers_switch(model: &ModelState) -> bool {
    model.choices.iter().any(|c| c.id != model.current)
}

impl ConversationPane {
    pub(super) fn turn(&self) -> Option<TurnState> {
        self.controls.as_ref().map(|c| c.turn)
    }

    pub(super) fn between_turns(&self) -> bool {
        self.pending
            .between_turns(self.turn(), !self.scene.requests.is_empty())
    }

    pub(super) fn model(&self) -> Option<&ModelState> {
        self.controls.as_ref()?.model.as_deref()
    }

    pub(super) fn can_pick(&self) -> bool {
        self.between_turns() && self.model_chip.as_ref().is_some_and(|chip| chip.switchable)
    }

    pub(super) fn select_request(&mut self, generation: u64, key: u64, cx: &mut Context<Self>) {
        let _ = self.sync();
        if self.scene.generation() == Some(generation)
            && let Some(i) = self.scene.pending_request(key)
        {
            self.scene.selected = Some(i);
            self.picker = false;
        }
        cx.notify();
    }

    pub(super) fn send_draft(&mut self, cx: &mut Context<Self>) {
        let Some(generation) = self.scene.generation() else {
            return;
        };
        let field = self.editor.read(cx);
        if self.picker || self.scene.selected.is_some() || !field.sendable() {
            return;
        }
        let op = Command::draft(self.launch, field.edit_id(), field.value());
        self.dispatch(generation, op, cx);
    }

    pub(super) fn dispatch(&mut self, generation: u64, op: Command, cx: &mut Context<Self>) {
        // Revalidate against the latest socket cut, not just the last painted frame.
        let _ = self.sync();
        if self.scene.generation() != Some(generation) {
            cx.notify();
            return;
        }
        let allowed = match &op {
            Command::Prompt { .. } => !self.picker && self.between_turns(),
            Command::Close(id) => {
                self.launch == Some(*id)
                    && self.controls.is_some()
                    && !self.pending.0.iter().any(|f| f.action == Action::Close)
            }
            Command::Answer { key, option } => {
                self.pending.can_answer(self.turn(), *key)
                    && self.scene.selected.is_some_and(|i| {
                        matches!(self.scene.rows[i].item.as_ref(),
                    ConversationItem::Permission { request_key, options, outcome: None, .. }
                        if request_key == key && options.iter().any(|o| &o.id == option))
                    })
            }
            Command::Stop(turn_id) => {
                !self.pending.stopping()
                    && self.turn() == Some(TurnState::Running { turn_id: *turn_id })
            }
            Command::Model(id) => {
                self.picker
                    && self.between_turns()
                    && self
                        .model()
                        .is_some_and(|m| &m.current != id && m.choices.iter().any(|c| &c.id == id))
            }
        };
        if !allowed {
            cx.notify();
            return;
        }
        let action = op.action();
        self.pending.0.push(Flight {
            action,
            generation,
            before: self
                .controls
                .as_ref()
                .expect("enabled command has live controls")
                .clone(),
            accepted: false,
        });
        self.error = None;
        self.picker = false;
        let request =
            self.io
                .spawn(op.run(self.client.clone(), self.session, self.pane, self.launch));
        cx.spawn(async move |this, cx| {
            let result = request.await.map_err(anyhow::Error::from).and_then(|reply| reply);
            let _ = this.update(cx, |pane, cx| {
                let i = pane.pending.0.iter().position(|f| f.action == action && f.generation == generation)
                    .expect("in-flight command retained until its acknowledgement");
                match result {
                    Ok(()) => {
                        pane.pending.0[i].accepted = true;
                        if let Action::Prompt(edit) = action {
                            pane.editor.update(cx, |field, cx| field.submitted(edit, cx));
                        }
                    }
                    Err(e) => {
                        pane.pending.0.remove(i);
                        let name = match action { Action::Prompt(_) => "Message", Action::Answer(_) => "Permission answer", Action::Stop(_) => "Stop", Action::Model => "Model change", Action::Close => "Return to shell" };
                        pane.error = Some(format!("{name} not confirmed: {e:#}. Check the conversation before retrying.").into());
                    }
                }
                cx.notify();
            });
        }).detach();
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use astynomux_client::conversation::ModelChoice;

    #[test]
    fn quit_only_closes_the_named_foreground_not_a_dedicated_conversation() {
        for command in ["/exit", " /quit\n"] {
            assert!(matches!(
                Command::draft(Some(19), 3, command),
                Command::Close(19)
            ));
            assert!(
                matches!(Command::draft(None, 3, command), Command::Prompt { text, .. } if text == command)
            );
        }
        assert!(matches!(
            Command::draft(Some(19), 3, "/exit the loop"),
            Command::Prompt { .. }
        ));
    }

    #[test]
    fn no_commands_during_cancellation_even_if_the_request_is_still_visible() {
        let before = Arc::new(ConversationControls {
            turn: TurnState::Running { turn_id: 11 },
            ..Default::default()
        });
        let mut pending = Pending::default();
        assert!(pending.can_answer(Some(before.turn), 3));
        pending.0.push(Flight {
            action: Action::Stop(11),
            generation: 1,
            before: before.clone(),
            accepted: false,
        });
        assert!(!pending.can_answer(Some(before.turn), 3));
        let mut scene = Presentation::new();
        scene.sync(1, 1, &[], None, None);
        pending.0[0].accepted = true;
        pending.reconcile(&scene, Some(&before));
        assert!(pending.stopping());
        let cancelling = Arc::new(ConversationControls {
            turn: TurnState::Cancelling { turn_id: 11 },
            ..Default::default()
        });
        pending.reconcile(&scene, Some(&cancelling));
        assert!(!pending.stopping());
        assert!(!pending.can_answer(Some(cancelling.turn), 3));
        assert!(!pending.between_turns(Some(cancelling.turn), false));
        assert!(pending.between_turns(Some(TurnState::Interrupted), false));
        assert!(!pending.between_turns(None, false));
    }

    #[test]
    fn an_unsolicited_request_is_answerable_without_authorizing_a_new_turn() {
        let pending = Pending::default();
        for turn in [TurnState::AwaitingPermission, TurnState::SwitchingModel] {
            assert!(pending.can_answer(Some(turn), 3));
            assert!(!pending.between_turns(Some(turn), true));
        }
        assert!(!pending.can_answer(None, 3));
        assert!(!pending.can_answer(Some(TurnState::Stopped), 3));
    }

    #[test]
    fn fast_turn_cannot_duplicate_a_send_before_the_control_stream_catches_up() {
        let mut scene = Presentation::new();
        scene.sync(1, 1, &[], None, None);
        let initial = Arc::new(ConversationControls {
            turn: TurnState::Ready,
            ..Default::default()
        });
        let mut pending = Pending(vec![Flight {
            action: Action::Prompt(1),
            generation: 1,
            before: initial.clone(),
            accepted: true,
        }]);
        pending.reconcile(&scene, Some(&initial));
        assert!(!pending.between_turns(Some(TurnState::Ready), false));
        let finished = Arc::new(ConversationControls {
            turn: TurnState::Ready,
            ..Default::default()
        });
        pending.reconcile(&scene, Some(&finished));
        assert!(pending.between_turns(Some(TurnState::Ready), false));
        assert!(!pending.between_turns(Some(TurnState::Ready), true));
    }

    #[test]
    fn current_only_and_absent_choices_never_offer_a_switch() {
        let mut model = ModelState {
            current: "opaque-current".into(),
            choices: vec![],
        };
        assert!(!offers_switch(&model));
        model.choices.push(ModelChoice {
            id: model.current.clone(),
            name: "Pretty".into(),
        });
        assert!(!offers_switch(&model));
        model.choices.push(ModelChoice {
            id: "other".into(),
            name: "Pretty".into(),
        });
        assert!(offers_switch(&model));
    }
}
