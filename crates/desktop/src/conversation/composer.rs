use std::sync::Arc;

use astynomux_client::conversation::{ModelState, TurnState};
use gpui::{
    AnyElement, Context, Div, Hsla, SharedString, div, prelude::*, relative, rgb, uniform_list,
};

use super::{
    ConversationPane,
    input::{Command, offers_switch},
};
use crate::chrome::{
    CAPTION, CONVERSATION_WIDTH, Chrome, Icon, LG, MD, MODAL_SCRIM_OPACITY, PANE_RADIUS, RADIUS,
    ROW, SM, TASK_STACK_WIDTH, XL, XS, action, button, hint, icon,
};

pub(super) struct ModelChip {
    name: SharedString,
    pub switchable: bool,
}

impl From<&ModelState> for ModelChip {
    fn from(model: &ModelState) -> Self {
        let name = model
            .choices
            .iter()
            .find(|c| c.id == model.current)
            .map(|c| &c.name)
            .filter(|s| !s.is_empty())
            .unwrap_or(&model.current);
        Self {
            name: name.clone().into(),
            switchable: offers_switch(model),
        }
    }
}

pub(super) fn modal(dialog: impl IntoElement, c: Chrome) -> Div {
    div()
        .absolute()
        .inset_0()
        .occlude()
        .flex()
        .items_center()
        .justify_center()
        .p(MD)
        .bg(Hsla::from(rgb(c.strip)).opacity(MODAL_SCRIM_OPACITY))
        .child(dialog)
}

impl ConversationPane {
    pub(super) fn command_feedback(&self, c: Chrome) -> Option<Div> {
        if let Some(error) = self.error.as_ref() {
            return Some(
                div()
                    .text_size(CAPTION)
                    .text_color(rgb(c.error))
                    .child(error.clone()),
            );
        }
        self.pending.notice().map(|notice| {
            div()
                .text_size(CAPTION)
                .text_color(rgb(c.muted))
                .child(notice)
        })
    }

    fn model_button(&self, c: Chrome, cx: &Context<Self>) -> impl IntoElement + use<> {
        let chip = div()
            .id("conversation-model")
            .min_w_0()
            .max_w_full()
            .flex()
            .items_center()
            .gap(XS)
            .px(SM)
            .py(XS)
            .rounded(RADIUS)
            .bg(rgb(c.selected))
            .text_size(CAPTION)
            .child(icon(Icon::Agent, c.accent));
        let Some(model) = &self.model_chip else {
            return chip
                .child("Model not reported")
                .tooltip(|_, cx| hint("The harness has not reported a current model.", cx));
        };
        let chip = chip.child(div().min_w_0().truncate().child(model.name.clone()));
        if !model.switchable {
            return chip
                .child(
                    div()
                        .flex_none()
                        .text_color(rgb(c.muted))
                        .child("· Read only"),
                )
                .tooltip(|_, cx| hint("The harness does not offer other models.", cx));
        }
        if !self.can_pick() {
            return chip.tooltip(|_, cx| hint("Model changes are available between turns.", cx));
        }
        let generation = self.scene.generation();
        chip.cursor_pointer()
            .child(icon(Icon::ChevronDown, c.faint))
            .tooltip(|_, cx| hint("Choose a model", cx))
            .on_click(cx.listener(move |pane, _, _, cx| {
                let _ = pane.sync();
                pane.picker = pane.scene.generation() == generation && pane.can_pick();
                cx.notify();
            }))
    }

    pub(super) fn stop_button(
        &self,
        id: &'static str,
        c: Chrome,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        match self.turn()? {
            TurnState::Running { turn_id } if !self.pending.stopping() => {
                let generation = self.scene.generation()?;
                Some(
                    action(id, c)
                        .bg(rgb(c.selected))
                        .text_color(rgb(c.attention))
                        .child("Stop")
                        .on_click(cx.listener(move |pane, click: &gpui::ClickEvent, _, cx| {
                            if click.standard_click() && click.click_count() == 1 {
                                pane.dispatch(generation, Command::Stop(turn_id), cx);
                            }
                        }))
                        .into_any_element(),
                )
            }
            TurnState::Running { .. } | TurnState::Cancelling { .. } => Some(
                div()
                    .px(SM)
                    .text_color(rgb(c.muted))
                    .child("Stopping…")
                    .into_any_element(),
            ),
            _ => None,
        }
    }

    pub(super) fn composer(&self, show_editor: bool, c: Chrome, cx: &Context<Self>) -> Div {
        let label = match self.turn() {
            None => "Read only",
            Some(TurnState::Ready) => "Ready",
            Some(TurnState::AwaitingPermission) => "Waiting for permission",
            Some(TurnState::Running { .. }) if !self.scene.requests.is_empty() => {
                "Waiting for permission"
            }
            Some(TurnState::Running { .. }) => "Working",
            Some(TurnState::Cancelling { .. }) => "Cancelling",
            Some(TurnState::Interrupted) => "Interrupted",
            Some(TurnState::SwitchingModel) => "Switching model…",
            Some(TurnState::Stopped) => "Stopped",
        };
        let mut actions = div()
            .flex()
            .items_center()
            .gap(SM)
            .text_size(CAPTION)
            .child(div().text_color(rgb(c.muted)).child(label));
        if let Some(stop) = self.stop_button("stop-turn", c, cx) {
            actions = actions.child(stop);
        } else if self.controls.is_some() && self.turn() != Some(TurnState::Stopped) {
            if self.between_turns() && self.editor.read(cx).sendable() {
                actions = actions.child(
                    button("Send", c)
                        .bg(rgb(c.selected))
                        .text_color(rgb(c.focus))
                        .on_click(cx.listener(|pane, click: &gpui::ClickEvent, _, cx| {
                            if click.standard_click() && click.click_count() == 1 {
                                pane.send_draft(cx);
                            }
                        })),
                );
            } else {
                actions = actions.child(div().px(SM).text_color(rgb(c.faint)).child("Send"));
            }
        }
        let field = self.editor.read(cx);
        let box_ = div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(SM)
            .px(MD)
            .py(SM)
            .rounded(PANE_RADIUS)
            .border_1()
            .border_color(rgb(c.edge))
            .bg(rgb(c.surface))
            .when(show_editor, |d| d.child(self.editor.clone()))
            .when(!show_editor, |d| {
                d.child(div().h(XL).truncate().text_color(rgb(c.muted)).child(
                    if field.value().is_empty() {
                        "Message the agent…".into()
                    } else {
                        field.value().clone()
                    },
                ))
            })
            .child(
                div()
                    .min_w_0()
                    .w_full()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(SM)
                    .child(self.model_button(c, cx))
                    .child(actions),
            )
            .children(self.command_feedback(c));
        div()
            .w_full()
            .max_w(CONVERSATION_WIDTH)
            .flex_none()
            .px(LG)
            .pt(SM)
            .pb(LG)
            .child(box_)
    }

    pub(super) fn model_dialog(&self, c: Chrome, cx: &Context<Self>) -> Div {
        let model = Arc::clone(
            self.controls
                .as_ref()
                .and_then(|c| c.model.as_ref())
                .expect("open picker has harness choices"),
        );
        let generation = self
            .scene
            .generation()
            .expect("open picker has a live attachment");
        let pane = cx.weak_entity();
        let count = model.choices.len();
        let choices = uniform_list("harness-models", count, move |range, _, _| {
            range
                .map(|i| {
                    let choice = &model.choices[i];
                    let selected = choice.id == model.current;
                    let target: SharedString = choice.id.clone().into();
                    let pane = pane.clone();
                    let name = if choice.name.is_empty() {
                        &choice.id
                    } else {
                        &choice.name
                    };
                    div()
                        .id(("model-choice", i))
                        .h(ROW)
                        .w_full()
                        .min_w_0()
                        .px(SM)
                        .gap(SM)
                        .flex()
                        .items_center()
                        .text_size(CAPTION)
                        .child(div().min_w_0().truncate().child(name.clone()))
                        .when(name != &choice.id, |d| {
                            d.child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_color(rgb(c.muted))
                                    .child(target.clone()),
                            )
                        })
                        .when(selected, |d| {
                            d.child(div().flex_none().text_color(rgb(c.teal)).child("Current"))
                        })
                        .when(!selected, |d| {
                            d.cursor_pointer()
                                .hover(move |h| h.bg(rgb(c.selected)))
                                .on_click(move |_, _, cx| {
                                    let _ = pane.update(cx, |pane, cx| {
                                        pane.dispatch(
                                            generation,
                                            Command::Model(target.to_string()),
                                            cx,
                                        )
                                    });
                                })
                        })
                })
                .collect()
        })
        .w_full()
        .flex_1()
        .min_h_0();
        let header = div()
            .px(MD)
            .py(XS)
            .flex_none()
            .flex()
            .items_center()
            .justify_between()
            .child("Choose a model")
            .child(button("Close", c).on_click(cx.listener(|pane, _, _, cx| {
                pane.picker = false;
                cx.notify();
            })));
        modal(
            div()
                .w_full()
                .max_w(TASK_STACK_WIDTH)
                .h(ROW * (count.min(10) as f32 + 1.) + XS * 2.)
                .max_h(relative(1.))
                .min_h_0()
                .flex()
                .flex_col()
                .overflow_hidden()
                .rounded(PANE_RADIUS)
                .border_1()
                .border_color(rgb(c.edge))
                .bg(rgb(c.surface))
                .child(header)
                .child(choices),
            c,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use astynomux_client::conversation::ModelChoice;

    #[test]
    fn unlisted_current_model_does_not_impersonate_an_offered_choice() {
        let mut model = ModelState {
            current: "opaque".into(),
            choices: vec![ModelChoice {
                id: "other".into(),
                name: "Other Name".into(),
            }],
        };
        assert_eq!(ModelChip::from(&model).name.as_ref(), "opaque");
        model.choices.push(ModelChoice {
            id: "opaque".into(),
            name: "Current Name".into(),
        });
        assert_eq!(ModelChip::from(&model).name.as_ref(), "Current Name");
    }
}
