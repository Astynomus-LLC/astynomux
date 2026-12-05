mod permission;

use std::sync::Arc;

use astynomux_client::conversation::{
    ConversationItem, PermissionIntent, PermissionOutcome, PlanPriority, PlanStatus, Role,
    ToolCall, ToolStatus,
};
use gpui::{Context, Div, FontWeight, SharedString, div, prelude::*, relative, rgb};
use serde_json::Value;

use super::{ConversationPane, diff::DiffCard, text::Preview};
use crate::chrome::{
    BODY, CAPTION, Chrome, DOT, FAMILY, Icon, LG, LINE, MD, MICRO, MONO, PANE_RADIUS, RADIUS, SM,
    USER_MESSAGE_WIDTH, XS, XXS, action, icon,
};

pub(super) struct Card(Content);

enum Content {
    Message(Role, Preview),
    Tool(ToolCard),
    Diff(DiffCard),
    Plan(Vec<Step>),
    Permission(Request),
}

struct JsonField {
    value: Arc<Value>,
    preview: Preview,
}

impl JsonField {
    fn new(value: &Arc<Value>) -> Self {
        Self {
            value: value.clone(),
            preview: Preview::json(value),
        }
    }
}

struct ToolCard {
    heading: SharedString,
    description: Option<SharedString>,
    status: Option<ToolStatus>,
    arguments: Option<JsonField>,
    result: Option<JsonField>,
    locations: Vec<SharedString>,
}

impl From<&ToolCall> for ToolCard {
    fn from(call: &ToolCall) -> Self {
        let heading = call
            .title
            .as_deref()
            .or(call.name.as_deref())
            .unwrap_or(&call.tool_id);
        let name = call.name.as_deref().filter(|name| *name != heading);
        let kind = call
            .kind
            .as_deref()
            .filter(|kind| *kind != heading && Some(*kind) != name);
        let description = match (name, kind) {
            (Some(name), Some(kind)) => Some(format!("{name}  ·  {kind}").into()),
            (Some(text), None) | (None, Some(text)) => Some(text.to_owned().into()),
            (None, None) => None,
        };
        Self {
            heading: heading.to_owned().into(),
            description,
            status: call.status,
            arguments: call.arguments.as_ref().map(JsonField::new),
            result: call.result.as_ref().map(JsonField::new),
            locations: call
                .locations
                .iter()
                .map(|location| match location.line {
                    Some(line) => format!("{}:{line}", location.path).into(),
                    None => location.path.clone().into(),
                })
                .collect(),
        }
    }
}

struct Step {
    number: SharedString,
    text: SharedString,
    status: PlanStatus,
    priority: PlanPriority,
}

struct Request {
    request_key: u64,
    decision: Option<SharedString>,
    key: SharedString,
    tool_id: SharedString,
    options: Vec<(SharedString, SharedString, PermissionIntent)>,
}

impl From<&ConversationItem> for Card {
    fn from(item: &ConversationItem) -> Self {
        Self(match item {
            ConversationItem::Message { role, text, .. } => {
                Content::Message(*role, Preview::message(text))
            }
            ConversationItem::Tool { call, .. } => Content::Tool(call.as_ref().into()),
            ConversationItem::Diff {
                path,
                before,
                after,
                written,
                ..
            } => Content::Diff(DiffCard::new(path, before.as_deref(), after, *written)),
            ConversationItem::Plan { entries, .. } => Content::Plan(
                entries
                    .iter()
                    .enumerate()
                    .map(|(i, e)| Step {
                        number: format!("{:02}", i + 1).into(),
                        text: e.text.clone().into(),
                        priority: e.priority,
                        status: e.status,
                    })
                    .collect(),
            ),
            ConversationItem::Permission {
                request_key,
                tool_id,
                options,
                outcome,
                ..
            } => Content::Permission(Request {
                request_key: *request_key,
                decision: outcome.as_ref().map(|decision| match decision {
                    PermissionOutcome::Cancelled => "Cancelled".into(),
                    PermissionOutcome::Selected { option_id } => {
                        let label = options
                            .iter()
                            .find(|o| &o.id == option_id)
                            .map(|o| &o.label)
                            .unwrap_or(option_id);
                        format!("Answered · {label}").into()
                    }
                }),
                key: format!("Request #{request_key}").into(),
                tool_id: tool_id.clone().into(),
                options: options
                    .iter()
                    .map(|o| (o.label.clone().into(), o.id.clone().into(), o.intent))
                    .collect(),
            }),
        })
    }
}

fn column() -> Div {
    div().min_w_0().flex().flex_col()
}
fn line() -> Div {
    div().min_w_0().flex().items_center().flex_wrap().gap(SM)
}
fn label(text: impl Into<SharedString>, color: u32) -> Div {
    div()
        .text_size(CAPTION)
        .line_height(LINE)
        .text_color(rgb(color))
        .child(text.into())
}
fn heading(text: impl Into<SharedString>, color: u32) -> Div {
    div()
        .min_w_0()
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(color))
        .child(text.into())
}
fn panel(c: Chrome) -> Div {
    column()
        .w_full()
        .gap(SM)
        .p(MD)
        .rounded(PANE_RADIUS)
        .border_1()
        .border_color(rgb(c.edge))
        .bg(rgb(c.surface))
}
fn status(label_text: &'static str, color: u32) -> Div {
    line()
        .gap(XS)
        .child(div().flex_none().size(DOT).rounded_full().bg(rgb(color)))
        .child(label(label_text, color))
}

fn tool_status(state: Option<ToolStatus>, c: Chrome) -> Div {
    let (text, color) = match state {
        Some(ToolStatus::Pending) => ("Pending", c.attention),
        Some(ToolStatus::InProgress) => ("In progress", c.focus),
        Some(ToolStatus::Completed) => ("Completed", c.done),
        Some(ToolStatus::Failed) => ("Failed", c.error),
        None => ("Status not reported", c.muted),
    };
    status(text, color)
}

#[derive(Clone, Copy)]
enum Detail {
    Message,
    Arguments,
    Result,
}

impl Detail {
    fn id(self) -> &'static str {
        match self {
            Self::Message => "message",
            Self::Arguments => "arguments",
            Self::Result => "result",
        }
    }
}

impl ConversationPane {
    fn disclosure(
        &self,
        i: usize,
        field: Detail,
        c: Chrome,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let expanded = self.scene.rows[i].expanded[field as usize];
        action(field.id(), c)
            .id((field.id(), i))
            .text_color(rgb(c.focus))
            .child(if expanded { "Show less" } else { "Show all" })
            .on_click(cx.listener(move |this, _, _, cx| {
                this.scene.rows[i].expanded[field as usize] = !expanded;
                this.scene.remeasure(i);
                // If pinned, expanding a multi-page output should reveal its start,
                // not jump to its tail. Otherwise preserve the user's reading anchor.
                if !expanded
                    && this.scene.selected.is_none()
                    && this.scene.list.logical_scroll_top().item_ix == this.scene.rows.len()
                {
                    this.scene.list.scroll_to(gpui::ListOffset {
                        item_ix: i,
                        offset_in_item: Default::default(),
                    });
                }
                cx.notify();
            }))
    }

    fn json_field(
        &self,
        i: usize,
        field: Detail,
        data: Option<&JsonField>,
        c: Chrome,
        cx: &Context<Self>,
    ) -> Div {
        let name = match field {
            Detail::Arguments => "Arguments",
            Detail::Result => "Result",
            Detail::Message => unreachable!(),
        };
        let Some(data) = data else {
            return line()
                .gap(XS)
                .child(label(name, c.muted))
                .child(label("·  Not reported", c.muted));
        };
        let expanded = self.scene.rows[i].expanded[field as usize];
        let text = data.preview.display(expanded, || {
            serde_json::to_string_pretty(data.value.as_ref()).expect("serializing a JSON value")
        });
        column()
            .gap(XS)
            .child(
                line()
                    .justify_between()
                    .child(label(name, c.muted))
                    .when(data.preview.shortened, |d| {
                        d.child(self.disclosure(i, field, c, cx))
                    }),
            )
            .child(
                div()
                    .min_w_0()
                    .p(SM)
                    .rounded(RADIUS)
                    .bg(rgb(c.canvas))
                    .font_family(FAMILY)
                    .text_size(CAPTION)
                    .line_height(LINE)
                    .text_color(rgb(c.ink))
                    .child(text),
            )
    }

    fn tool_card(&self, i: usize, tool: &ToolCard, c: Chrome, cx: &Context<Self>) -> Div {
        let mut card = panel(c)
            .child(
                line()
                    .justify_between()
                    .child(
                        line()
                            .gap(XS)
                            .child(icon(Icon::Terminal, c.teal))
                            .child(label("Tool call", c.muted)),
                    )
                    .child(tool_status(tool.status, c)),
            )
            .child(heading(tool.heading.clone(), c.ink).text_size(MONO));
        if let Some(detail) = &tool.description {
            card = card.child(label(detail.clone(), c.muted).font_family(FAMILY));
        }
        card = card
            .child(self.json_field(i, Detail::Arguments, tool.arguments.as_ref(), c, cx))
            .child(self.json_field(i, Detail::Result, tool.result.as_ref(), c, cx));
        card = card.children(tool.locations.iter().map(|path| {
            line()
                .gap(XS)
                .child(icon(Icon::File, c.faint))
                .child(label(path.clone(), c.muted).font_family(FAMILY))
        }));
        card
    }

    pub(super) fn row(&self, i: usize, c: Chrome, cx: &Context<Self>) -> impl IntoElement + use<> {
        let row = &self.scene.rows[i];
        let outer = div()
            .id(("item", row.item.id()))
            .w_full()
            .min_w_0()
            .px(LG)
            .pt(SM)
            .pb(XS);
        match &row.card().0 {
            Content::Message(role, block) => {
                let (name, color) = match role {
                    Role::User => ("User", c.focus),
                    Role::Agent => ("Agent", c.teal),
                    Role::Thought => ("Thought", c.accent),
                };
                let mut message = column()
                    .gap(XS)
                    .when(*role == Role::User, |d| {
                        d.max_w(relative(USER_MESSAGE_WIDTH))
                            .p(MD)
                            .rounded(PANE_RADIUS)
                            .bg(rgb(c.surface))
                    })
                    .when(*role == Role::Thought, |d| {
                        d.pl(MD).border_l_1().border_color(rgb(c.accent))
                    })
                    .child(
                        line()
                            .gap(XS)
                            .child(div().w(SM).h(XXS).rounded_full().bg(rgb(color)))
                            .child(heading(name, color).text_size(CAPTION)),
                    );
                let text = block.display(row.expanded[Detail::Message as usize], || {
                    let ConversationItem::Message { text, .. } = row.item.as_ref() else {
                        unreachable!()
                    };
                    text.clone()
                });
                message = message.child(
                    div()
                        .text_size(MONO)
                        .line_height(LINE + XS)
                        .text_color(rgb(if *role == Role::Thought {
                            c.muted
                        } else {
                            c.ink
                        }))
                        .child(text),
                );
                if block.shortened {
                    message =
                        message.child(line().child(self.disclosure(i, Detail::Message, c, cx)));
                }
                outer
                    .when(*role == Role::User, |d| d.flex().flex_col().items_end())
                    .child(message)
            }
            Content::Tool(tool) => outer.child(self.tool_card(i, tool, c, cx)),
            Content::Diff(diff) => outer.child(diff.render(c)),
            Content::Plan(steps) => outer.child(plan(steps, c)),
            Content::Permission(request) => {
                let mut header = line().justify_between();
                if let Some(decision) = &request.decision {
                    header = header
                        .child(heading("Permission request", c.muted))
                        .child(label(decision.clone(), c.ink));
                } else if self.scene.requests.contains(&i) {
                    let generation = self.scene.generation().expect("rendered transcript");
                    let key = request.request_key;
                    header = header
                        .child(heading("Permission pending", c.attention))
                        .child(
                            action("view-permission", c)
                                .id(("view-permission", key))
                                .bg(rgb(c.selected))
                                .child("View request")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.select_request(generation, key, cx)
                                })),
                        );
                } else {
                    header = header
                        .child(heading("Permission request", c.muted))
                        .child(label("Unanswered", c.muted));
                }
                outer.child(
                    panel(c).child(header).child(
                        line()
                            .child(label(request.key.clone(), c.muted))
                            .child(label(request.tool_id.clone(), c.ink).font_family(FAMILY)),
                    ),
                )
            }
        }
    }
}

fn plan(steps: &[Step], c: Chrome) -> Div {
    let card = panel(c).child(heading("Plan", c.ink).text_size(MONO));
    if steps.is_empty() {
        return card.child(label("No plan entries", c.muted));
    }
    card.children(steps.iter().map(|step| {
        let (state, color) = match step.status {
            PlanStatus::Pending => ("Pending", c.muted),
            PlanStatus::InProgress => ("In progress", c.focus),
            PlanStatus::Completed => ("Completed", c.done),
        };
        let priority = match step.priority {
            PlanPriority::Low => "Low priority",
            PlanPriority::Medium => "Medium priority",
            PlanPriority::High => "High priority",
        };
        div()
            .flex()
            .gap(SM)
            .pt(SM)
            .border_t_1()
            .border_color(rgb(c.edge))
            .child(
                label(step.number.clone(), c.faint)
                    .font_family(FAMILY)
                    .flex_none(),
            )
            .child(
                column()
                    .flex_1()
                    .gap(XXS)
                    .child(
                        div()
                            .text_size(BODY)
                            .line_height(LINE)
                            .child(step.text.clone()),
                    )
                    .child(
                        line()
                            .child(status(state, color))
                            .child(label(priority, c.muted).text_size(MICRO)),
                    ),
            )
    }))
}
