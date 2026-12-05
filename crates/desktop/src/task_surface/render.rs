use super::{changes::Tone, *};
use crate::{
    chrome::{
        BODY, CAPTION, Chrome, DOT, FAMILY, FILES_WIDTH, HAIR, HEADER, Icon, LINE, MD, PANE_RADIUS,
        RADIUS, ROW, SM, TASK_STACK_WIDTH, XS, button, hint, icon,
    },
    task_source::github::Host,
};
use gpui::{AnyElement, Div, FontWeight, SharedString, div, list, relative, rgb};

fn note(text: impl Into<SharedString>, color: u32) -> Div {
    div()
        .text_size(CAPTION)
        .line_height(LINE)
        .text_color(rgb(color))
        .child(text.into())
}
fn heading(text: impl Into<SharedString>, c: Chrome) -> Div {
    note(text, c.muted).font_weight(FontWeight::SEMIBOLD)
}
fn row() -> Div {
    div().flex().items_center().gap(SM).min_w_0()
}

fn panel(c: Chrome) -> Div {
    div()
        .rounded(RADIUS)
        .border_1()
        .border_color(rgb(c.edge))
        .bg(rgb(c.canvas))
}

impl TaskSurface {
    fn host_section(&self, host: &Host, c: Chrome, cx: &mut Context<Self>) -> Div {
        let mut section = div().flex().flex_col().gap(XS);
        let mut pull = row().flex_wrap().child(heading("Pull request", c));
        match &host.pull {
            Ok(Some(p)) => {
                let url = p.url.clone(); // verified canonical GitHub PR, never a review-body URL
                pull = pull
                    .child(
                        div()
                            .id("open-pr")
                            .min_w_0()
                            .truncate()
                            .cursor_pointer()
                            .text_color(rgb(c.teal))
                            .hover(|d| d.underline())
                            .on_click(move |_, _, cx| cx.open_url(&url))
                            .child(format!("#{}  {}", p.number, p.title)),
                    )
                    .child(note(format!("{} → {}", p.state, p.base), c.muted));
            }
            Ok(None) => {
                if let Some(reason) = &host.create_disabled {
                    pull = pull.child(note(reason.clone(), c.muted));
                } else {
                    pull = pull.child(note("No open pull request", c.muted));
                    if self.writing.is_none() {
                        pull = pull.child(
                            button("Create PR", c)
                                .bg(rgb(c.selected))
                                .text_color(rgb(c.ink))
                                .on_click(cx.listener(|this, _, _, cx| this.create_pr(cx))),
                        );
                    }
                }
            }
            Err(e) => pull = pull.child(note(e.clone(), c.error)),
        }
        section = section.child(pull);
        if let Err(e) = &host.comments {
            section = section.child(note(format!("Review comments: {e}"), c.error));
        }
        let ci = match &host.ci {
            Err(e) => return section.child(note(format!("CI unavailable: {e}"), c.error)),
            Ok(ci) => ci,
        };
        let (label, color) = match ci.state.as_str() {
            "failing" => ("CI failing", c.error),
            "pending" => ("CI pending", c.attention),
            "success" => ("CI passing", c.done),
            "skipped" => ("CI skipped", c.muted),
            "unpublished" => ("CI · unpublished", c.muted),
            "no CI" => ("No CI configured", c.muted),
            "no reports" => ("No checks reported", c.muted),
            _ => ("CI unknown", c.muted),
        };
        let mut status = row()
            .flex_wrap()
            .child(div().flex_none().size(DOT).rounded_full().bg(rgb(color)))
            .child(heading(label, c).text_color(rgb(color)));
        if let Some(sha) = &ci.sha {
            status = status
                .child(note(sha.chars().take(8).collect::<String>(), c.muted).font_family(FAMILY));
        }
        if !ci.checks.is_empty() {
            status = status.child(
                button(
                    if self.expanded_ci {
                        "Hide details"
                    } else if ci.state == "failing" {
                        "Show failure"
                    } else {
                        "Show checks"
                    },
                    c,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.expanded_ci = !this.expanded_ci;
                    cx.notify();
                })),
            );
        }
        section = section.child(status);
        if !ci.explanation.is_empty() {
            section = section.child(note(ci.explanation.clone(), c.muted));
        }
        if self.expanded_ci {
            for (i, check) in ci
                .checks
                .iter()
                .enumerate()
                .filter(|(_, check)| ci.state != "failing" || check.state == "failing")
            {
                let failing = check.state == "failing";
                let title = row()
                    .flex_wrap()
                    .child(
                        heading(format!("{} · {}", check.name, check.state), c)
                            .when(failing, |d| d.text_color(rgb(c.error))),
                    )
                    .when(failing && self.writing.is_none(), |d| {
                        d.child(
                            button("Ask agent to fix CI", c)
                                .id(("ask-fix", i))
                                .bg(rgb(c.selected))
                                .text_color(rgb(c.ink))
                                .on_click(cx.listener(move |this, _, _, cx| this.ask_fix(i, cx))),
                        )
                    });
                let mut details = panel(c)
                    .px(SM)
                    .py(XS)
                    .child(title)
                    .child(note(check.summary.clone(), c.ink));
                if let Some(url) = &check.url {
                    details = details.child(note(url.clone(), c.muted));
                }
                section = section.child(details);
            }
        }
        section
    }

    fn file_row(&self, i: usize, c: Chrome, cx: &mut Context<Self>) -> AnyElement {
        let Some(file) = self.files.get(i) else {
            return div().into_any_element();
        };
        let selected = self.selected == Some(i);
        let path: SharedString = file.path.clone().into();
        let mut item = row()
            .id(("task-file", i))
            .h(ROW)
            .w_full()
            .px(SM)
            .rounded(RADIUS)
            .cursor_pointer()
            .text_color(rgb(if selected { c.ink } else { c.muted }))
            .when(selected, |d| d.bg(rgb(c.selected)))
            .hover(move |d| d.bg(rgb(c.selected)).text_color(rgb(c.ink)))
            .child(icon(Icon::File, if selected { c.accent } else { c.muted }))
            .child(div().min_w_0().flex_1().truncate().child(path.clone()))
            .tooltip(move |_, cx| hint(path.clone(), cx));
        if let Some(f) = file
            .local
            .and_then(|n| self.diff.as_ref()?.as_ref().ok()?.files.get(n))
        {
            item = match (f.added, f.removed) {
                (Some(a), Some(d)) => item
                    .child(note(format!("+{a}"), c.done))
                    .child(note(format!("−{d}"), c.error)),
                _ => item.child(note("binary", c.muted)),
            };
        } else {
            item = item.child(note("review", c.accent));
        }
        item.on_click(cx.listener(move |this, _, _, cx| this.choose(i, cx)))
            .into_any_element()
    }

    fn detail_row(&self, i: usize, c: Chrome) -> AnyElement {
        let Some(file) = self.selected.and_then(|n| self.files.get(n)) else {
            return div().into_any_element();
        };
        if let Some(comment) = file.reviews.get(i).and_then(|&n| self.comments().get(n)) {
            let location = match comment.line {
                Some(line) => format!("{}:{line} · {}", comment.path, comment.side),
                None => format!("{} · file", comment.path),
            };
            let title = format!(
                "@{}   ·   PR {location}{}",
                comment.author,
                if comment.outdated { " · outdated" } else { "" }
            );
            return div()
                .w_full()
                .pb(XS)
                .child(
                    panel(c)
                        .w_full()
                        .px(SM)
                        .py(XS)
                        .child(heading(title, c).text_color(rgb(c.accent)))
                        .child(
                            div()
                                .text_size(BODY)
                                .line_height(LINE)
                                .child(comment.body.clone()),
                        ),
                )
                .into_any_element();
        }
        let line = i - file.reviews.len();
        let Some(patch) = &self.patch else {
            return note(
                if file.local.is_some() {
                    "Reading hunks…"
                } else if matches!(self.diff, Some(Ok(_))) {
                    "No local change for this review path."
                } else {
                    "No worktree patch available."
                },
                c.muted,
            )
            .into_any_element();
        };
        let patch = match patch {
            Ok(p) if line < p.lines.len() => p,
            Ok(_) => return note("No text hunk for this change.", c.muted).into_any_element(),
            Err(e) => return note(e.clone(), c.error).into_any_element(),
        };
        let (text, tone) = patch.line(line);
        let color = match tone {
            Tone::Meta => c.muted,
            Tone::Hunk => c.accent,
            Tone::Add => c.done,
            Tone::Remove => c.error,
            Tone::Context => c.ink,
        };
        let first = line == 0 || tone == Tone::Hunk;
        let last = patch
            .lines
            .get(line + 1)
            .is_none_or(|(_, tone)| *tone == Tone::Hunk);
        let content = div()
            .w_full()
            .px(SM)
            .min_h(LINE)
            .text_size(CAPTION)
            .line_height(LINE)
            .text_color(rgb(color))
            .font_family(FAMILY)
            .bg(rgb(if tone == Tone::Hunk {
                c.selected
            } else {
                c.canvas
            }))
            .border_l_1()
            .border_r_1()
            .border_color(rgb(c.edge))
            .when(first, |d| d.border_t_1().rounded_t(RADIUS))
            .when(last, |d| d.border_b_1().rounded_b(RADIUS))
            .child(text.to_owned());
        div()
            .w_full()
            .when(first && line != 0, |d| d.pt(SM))
            .child(content)
            .into_any_element()
    }

    fn diff_section(&self, c: Chrome, cx: &mut Context<Self>) -> Div {
        let area = div()
            .flex_1()
            .min_h_0()
            .flex()
            .when(self.stacked_files, |d| d.flex_col());
        let summary = match &self.diff {
            Some(Ok(diff)) => format!("Changed files  ·  {}", diff.files.len()),
            Some(Err(_)) => "Files".into(),
            None => "Reading files…".into(),
        };
        let mut nav = div()
            .min_h_0()
            .flex_none()
            .flex()
            .flex_col()
            .p(SM)
            .gap(XS)
            .bg(rgb(c.canvas))
            .border_color(rgb(c.edge))
            .when(self.stacked_files, |d| {
                d.h(LINE + SM * 2. + XS + HAIR + ROW * self.files.len().min(3) as f32)
                    .max_h(relative(0.45))
                    .w_full()
                    .border_b_1()
            })
            .when(!self.stacked_files, |d| {
                d.w(relative(0.32)).max_w(FILES_WIDTH).border_r_1()
            })
            .child(heading(summary, c).px(SM));
        let weak = cx.weak_entity();
        nav = nav.child(
            list(self.file_list.clone(), move |i, _, cx| {
                weak.update(cx, |this, cx| this.file_row(i, c, cx))
                    .unwrap_or_else(|_| div().into_any_element())
            })
            .flex_1()
            .min_h_0(),
        );
        let mut detail = div()
            .min_w_0()
            .min_h_0()
            .flex_1()
            .flex()
            .flex_col()
            .gap(SM)
            .p(SM);
        if let Some(Err(e)) = &self.diff {
            detail = detail.child(note(format!("Diff unavailable: {e}"), c.error));
        }
        if let Some(file) = self.selected.and_then(|i| self.files.get(i)) {
            let path: SharedString = file.path.clone().into();
            let mut title = row().child(icon(Icon::File, c.muted)).child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_weight(FontWeight::MEDIUM)
                    .id("selected-file-path")
                    .child(path.clone())
                    .tooltip(move |_, cx| hint(path.clone(), cx)),
            );
            if let Some(f) = file
                .local
                .and_then(|i| self.diff.as_ref()?.as_ref().ok()?.files.get(i))
            {
                title = title.child(note(f.status.clone(), c.muted));
            }
            if !file.reviews.is_empty() {
                title = title.child(note(format!("{} review", file.reviews.len()), c.accent));
            }
            let weak = cx.weak_entity();
            detail = detail.child(title).child(
                list(self.detail_list.clone(), move |i, _, cx| {
                    weak.update(cx, |this, _| this.detail_row(i, c))
                        .unwrap_or_else(|_| div().into_any_element())
                })
                .flex_1()
                .min_h_0(),
            );
        } else if matches!(self.diff, Some(Ok(_))) {
            detail = detail.child(note("No changes against the base.", c.muted));
        }
        area.child(nav).child(detail)
    }
}

impl Render for TaskSurface {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = Chrome::current(cx);
        let mut page = div()
            .size_full()
            .min_w_0()
            .min_h_0()
            .rounded(PANE_RADIUS)
            .border_1()
            .border_color(rgb(c.edge))
            .track_focus(&self.focus)
            .overflow_hidden()
            .flex()
            .flex_col()
            .text_size(BODY)
            .text_color(rgb(c.ink))
            .line_height(LINE)
            .bg(rgb(c.surface));
        let mut identity = row()
            .flex_1()
            .min_w_0()
            .child(icon(Icon::Branch, c.accent))
            .child(
                div()
                    .flex_none()
                    .font_weight(FontWeight::MEDIUM)
                    .child("Task"),
            );
        if let Some(Ok((repo, base))) = &self.source {
            let location = self
                .host
                .as_ref()
                .and_then(|r| r.as_ref().ok())
                .map(|h| h.repository.as_str());
            let description: SharedString = format!(
                "{}{}{}   →   {}",
                location.unwrap_or_default(),
                if location.is_some() { "   ·   " } else { "" },
                repo.branch,
                base.as_ref().map_or("unknown base", |b| b.label.as_str())
            )
            .into();
            identity = identity.child(
                note(description.clone(), c.muted)
                    .id("task-branch")
                    .min_w_0()
                    .truncate()
                    .tooltip(move |_, cx| hint(description.clone(), cx)),
            );
        }
        page = page.child(
            row()
                .flex_none()
                .h(HEADER)
                .px(MD)
                .border_b_1()
                .border_color(rgb(c.edge))
                .child(identity)
                .when(self.writing.is_none(), |d| {
                    d.child(
                        button("Refresh", c)
                            .on_click(cx.listener(|this, _, _, cx| this.refresh(cx))),
                    )
                }),
        );
        match &self.source {
            None => return page.child(note("Reading session worktree…", c.muted).p(MD)),
            Some(Err(e)) => return page.child(note(e.clone(), c.muted).p(MD)),
            Some(Ok(_)) => (),
        }
        let mut host = div()
            .id("task-delivery")
            .flex_none()
            .max_h(relative(0.4))
            .overflow_y_scroll()
            .px(MD)
            .py(SM)
            .border_b_1()
            .border_color(rgb(c.edge));
        host = match &self.host {
            None => host.child(note("Reading pull request and CI…", c.muted)),
            Some(Ok(h)) => host.child(self.host_section(h, c, cx)),
            Some(Err(e)) => host.child(note(
                format!("Pull requests and CI unavailable: {e}"),
                c.muted,
            )),
        };
        if let Some(label) = self.writing {
            host = host.child(note(label, c.muted));
        }
        if let Some(result) = &self.receipt {
            host = host.child(match result {
                Ok(text) => note(text.clone(), c.done),
                Err(text) => note(text.clone(), c.error),
            });
        }
        // The preview may take over half the window. Use the laid-out task header
        // (full pane width), not the window bounds, to orient the two lists.
        let task = cx.weak_entity();
        let stacked = self.stacked_files;
        page.child(host)
            .child(self.diff_section(c, cx))
            .on_children_prepainted(move |bounds, window, _| {
                let narrow = bounds[0].size.width < TASK_STACK_WIDTH;
                if narrow != stacked {
                    let task = task.clone();
                    window.on_next_frame(move |_, cx| {
                        let _ = task.update(cx, |task, cx| {
                            task.stacked_files = narrow;
                            cx.notify();
                        });
                    });
                }
            })
    }
}
