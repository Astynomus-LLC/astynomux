use gpui::relative;

use super::*;
use crate::{
    chrome::{TASK_STACK_WIDTH, hint},
    conversation::{composer::modal, input::Command},
};

fn intent_label(intent: PermissionIntent) -> &'static str {
    match intent {
        PermissionIntent::AllowOnce => "Allow once",
        PermissionIntent::AllowAlways => "Always allow",
        PermissionIntent::RejectOnce => "Reject once",
        PermissionIntent::RejectAlways => "Always reject",
    }
}

impl ConversationPane {
    pub(in crate::conversation) fn permission_dialog(
        &self,
        i: usize,
        c: Chrome,
        cx: &Context<Self>,
    ) -> Div {
        let Content::Permission(request) = &self.scene.rows[i].card().0 else {
            unreachable!("selection indexes a permission in this attachment")
        };
        let generation = self.scene.generation().expect("rendered request");
        let key = request.request_key;
        let enabled = self.pending.can_answer(self.turn(), key);
        let mut body = column()
            .id(("permission-detail", key))
            .min_h_0()
            .overflow_y_scroll()
            .p(LG)
            .gap(MD);
        body = body.child(label(request.key.clone(), c.muted));
        let tool_index = self.scene.tool(request.tool_id.as_ref());
        if let Some(j) = tool_index {
            let Content::Tool(tool) = &self.scene.rows[j].card().0 else {
                unreachable!("indexed tool")
            };
            let mut operation = column()
                .gap(XS)
                .child(heading(tool.heading.clone(), c.ink).text_size(MONO));
            if let Some(description) = &tool.description {
                operation = operation.child(label(description.clone(), c.muted));
            }
            body = body.child(operation).child(self.json_field(
                j,
                Detail::Arguments,
                tool.arguments.as_ref(),
                c,
                cx,
            ));
        } else {
            // References can precede their tool row. Never borrow the most recent
            // tool, or infer a command from an option label or nearby message.
            body = body
                .child(heading(request.tool_id.clone(), c.ink).font_family(FAMILY))
                .child(label("Tool details have not been reported.", c.muted));
        }
        let mut choices = line();
        if request.options.is_empty() {
            choices = choices.child(label("No choices reported", c.muted));
        }
        for (label_text, id, intent) in &request.options {
            let intent = intent_label(*intent);
            let tooltip_id = id.clone();
            let option_id = id.clone();
            choices = choices.child(
                div()
                    .id(id.clone())
                    .px(SM)
                    .py(XS)
                    .rounded(RADIUS)
                    .border_1()
                    .border_color(rgb(c.edge))
                    .bg(rgb(c.selected))
                    .child(label(
                        label_text.clone(),
                        if enabled { c.ink } else { c.muted },
                    ))
                    .tooltip(move |_, cx| hint(format!("{intent} · {tooltip_id}"), cx))
                    .when(enabled, |d| {
                        d.cursor_pointer()
                            .hover(move |h| h.border_color(rgb(c.focus)))
                            .on_click(cx.listener(move |this, click: &gpui::ClickEvent, _, cx| {
                                // A rapid second click must not answer the *next* dialog.
                                if click.standard_click() && click.click_count() == 1 {
                                    this.dispatch(
                                        generation,
                                        Command::Answer {
                                            key,
                                            option: option_id.to_string(),
                                        },
                                        cx,
                                    );
                                }
                            }))
                    }),
            );
        }
        // Keep the actual decision targets visible even when the user expands
        // pages of arguments. A large harness option set scrolls independently.
        let choices = column()
            .id(("permission-options", key))
            .flex_none()
            .max_h(LINE * 7.)
            .overflow_y_scroll()
            .px(LG)
            .py(SM)
            .border_t_1()
            .border_color(rgb(c.edge))
            .gap(XS)
            .child(heading("Choices", c.ink))
            .child(choices)
            .child(label(
                if self.controls.is_some() {
                    "Closing leaves this request unanswered."
                } else {
                    "Read only. This daemon does not report live permission controls."
                },
                c.muted,
            ));

        let mut dialog = column()
            .id("permission-dialog")
            .w_full()
            .max_w(TASK_STACK_WIDTH)
            .max_h(relative(1.))
            .rounded(PANE_RADIUS)
            .overflow_hidden()
            .border_1()
            .border_color(rgb(c.edge))
            .bg(rgb(c.surface))
            .child(
                div()
                    .w_full()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(SM)
                    .px(LG)
                    .py(MD)
                    .border_b_1()
                    .border_color(rgb(c.edge))
                    .child(
                        heading("Permission request", c.attention)
                            .flex_1()
                            .truncate()
                            .text_size(MONO),
                    )
                    .children(self.stop_button("stop-at-permission", c, cx))
                    .child(
                        action("close-request", c)
                            .child("Close")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.scene.selected = None;
                                cx.notify();
                            })),
                    ),
            )
            .children(self.command_feedback(c).map(|notice| notice.px(LG).py(XS)))
            .child(body)
            .child(choices);
        if self.scene.requests.len() > 1 {
            let (prev, next) = self.scene.neighbors(i);
            let position = self.scene.requests.range(..=i).count();
            let mut paging = line()
                .flex_none()
                .justify_between()
                .px(LG)
                .py(SM)
                .border_t_1()
                .border_color(rgb(c.edge))
                .child(label(
                    format!("{position} of {} requests", self.scene.requests.len()),
                    c.muted,
                ));
            let mut navigation = line();
            for (target, name) in [(prev, "Previous"), (next, "Next")] {
                if let Some(target_key) = target.and_then(|index| self.scene.request_key(index)) {
                    navigation =
                        navigation.child(action(name, c).bg(rgb(c.selected)).child(name).on_click(
                            cx.listener(move |this, _, _, cx| {
                                this.select_request(generation, target_key, cx);
                            }),
                        ));
                }
            }
            paging = paging.child(navigation);
            dialog = dialog.child(paging);
        }
        // A GPUI modal inside this pane's bounds. Other dashboard panes remain
        // usable; the backdrop occludes mouse and wheel events to this transcript.
        modal(dialog, c)
    }
}
