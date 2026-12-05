use std::{cell::Cell, ops::Range, rc::Rc};

use gpui::{Div, SharedString, Stateful, div, prelude::*, rgb};
use imara_diff::{Algorithm, Diff, InternedInput};

use crate::chrome::{
    CAPTION, Chrome, FAMILY, Icon, LINE, MD, MICRO, RADIUS, SM, XS, action, hint, icon,
};

const PREVIEW_ROWS: usize = 8;
const PAGE_ROWS: usize = 24;
// A minified file can be a single line. Bound text shaping as well as element count.
const FRAGMENT_BYTES: usize = 384;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Sign {
    Context,
    Remove,
    Add,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Ending {
    Lf,
    Crlf,
    None,
    Continued,
}

impl Ending {
    fn label(self) -> Option<&'static str> {
        match self {
            Self::Crlf => Some("CRLF"),
            Self::None => Some("No final newline"),
            Self::Lf | Self::Continued => None,
        }
    }
}

struct Row {
    end: usize,
    sign: Sign,
    ending: Ending,
}

/// One contiguous buffer, including context only once. Rows are byte offsets,
/// not a second copy of the source strings or a prebuilt GPUI element tree.
#[derive(Default)]
struct Patch {
    body: String,
    rows: Vec<Row>,
    added: usize,
    removed: usize,
    first_change: Option<usize>,
}

impl Patch {
    fn compare(before: &str, after: &str) -> Self {
        let mut patch = Self::default();
        if before == after {
            return patch;
        }
        if before.is_empty() || after.is_empty() {
            let (sign, text) = if before.is_empty() {
                (Sign::Add, after)
            } else {
                (Sign::Remove, before)
            };
            for line in text.split_inclusive('\n') {
                patch.push(sign, line);
            }
            return patch;
        }

        // imara's str tokens include their terminators. Histogram uses a
        // bounded-search Myers fallback for high-frequency repeated lines.
        let input = InternedInput::new(before, after);
        let mut diff = Diff::compute(Algorithm::Histogram, &input);
        diff.postprocess_lines(&input);
        let mut previous = 0;
        for h in diff.hunks() {
            for &token in &input.before[previous..h.before.start as usize] {
                patch.push(Sign::Context, input.interner[token]);
            }
            for &token in &input.before[h.before.start as usize..h.before.end as usize] {
                patch.push(Sign::Remove, input.interner[token]);
            }
            for &token in &input.after[h.after.start as usize..h.after.end as usize] {
                patch.push(Sign::Add, input.interner[token]);
            }
            previous = h.before.end as usize;
        }
        for &token in &input.before[previous..] {
            patch.push(Sign::Context, input.interner[token]);
        }
        patch
    }

    fn push(&mut self, sign: Sign, line: &str) {
        match sign {
            Sign::Add => self.added += 1,
            Sign::Remove => self.removed += 1,
            Sign::Context => (),
        }
        if sign != Sign::Context && self.first_change.is_none() {
            self.first_change = Some(self.rows.len());
        }
        let (mut text, ending) = if let Some(body) = line.strip_suffix("\r\n") {
            (body, Ending::Crlf)
        } else if let Some(body) = line.strip_suffix('\n') {
            (body, Ending::Lf)
        } else {
            (line, Ending::None)
        };
        while text.len() > FRAGMENT_BYTES {
            let end = text.floor_char_boundary(FRAGMENT_BYTES);
            self.fragment(sign, &text[..end], Ending::Continued);
            text = &text[end..];
        }
        self.fragment(sign, text, ending);
    }

    fn fragment(&mut self, sign: Sign, text: &str, ending: Ending) {
        self.body.push_str(text);
        self.rows.push(Row {
            end: self.body.len(),
            sign,
            ending,
        });
    }

    fn text(&self, index: usize) -> &str {
        let start = if index == 0 {
            0
        } else {
            self.rows[index - 1].end
        };
        &self.body[start..self.rows[index].end]
    }

    fn visible(&self, page: Option<usize>) -> Range<usize> {
        let count = self.rows.len();
        let (start, limit) = match page {
            Some(page) => (page * PAGE_ROWS, PAGE_ROWS),
            None => (
                self.first_change
                    .unwrap_or(0)
                    .saturating_sub(2)
                    .min(count.saturating_sub(PREVIEW_ROWS)),
                PREVIEW_ROWS,
            ),
        };
        start..(start + limit).min(count)
    }

    fn render_row(&self, index: usize, c: Chrome) -> Div {
        let row = &self.rows[index];
        let (sign, tone) = match row.sign {
            Sign::Add => ("+", c.done),
            Sign::Remove => ("-", c.error),
            Sign::Context => (" ", c.muted),
        };
        let continuation = index > 0 && self.rows[index - 1].ending == Ending::Continued;
        div()
            .flex_none()
            .flex()
            .items_center()
            .gap(SM)
            .px(MD)
            .min_h(LINE)
            .font_family(FAMILY)
            .text_size(CAPTION)
            .line_height(LINE)
            .text_color(rgb(tone))
            .whitespace_nowrap()
            .child(if continuation { "↳" } else { sign })
            .child(self.text(index).to_owned())
            .when_some(row.ending.label(), |d, label| {
                d.child(div().text_size(MICRO).text_color(rgb(c.faint)).child(label))
            })
    }
}

pub(super) struct DiffCard {
    path: SharedString,
    written: bool,
    no_preimage: bool,
    patch: Patch,
    page: Rc<Cell<Option<usize>>>,
}

impl DiffCard {
    pub(super) fn new(path: &str, before: Option<&str>, after: &str, written: bool) -> Self {
        Self {
            path: path.to_owned().into(),
            written,
            no_preimage: before.is_none(),
            patch: Patch::compare(before.unwrap_or_default(), after),
            page: Rc::default(),
        }
    }

    fn provenance(&self) -> &'static str {
        if self.written {
            "Written by host"
        } else {
            "Proposed"
        }
    }

    fn empty_note(&self) -> &'static str {
        if self.no_preimage {
            "Empty file"
        } else {
            "No text changes"
        }
    }

    fn button(&self, label: &'static str, to: Option<usize>, c: Chrome) -> Stateful<Div> {
        let page = self.page.clone();
        action(label, c)
            .child(label)
            .on_click(move |_, window, cx| {
                page.set(to);
                cx.stop_propagation();
                window.refresh();
            })
    }

    pub(super) fn render(&self, c: Chrome) -> impl IntoElement + use<> {
        let path = self.path.clone();
        let title = div()
            .flex()
            .gap(SM)
            .items_center()
            .px(MD)
            .pt(SM)
            .child(icon(Icon::File, c.muted))
            .child(
                div()
                    .id("path")
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_family(FAMILY)
                    .text_color(rgb(c.ink))
                    .child(path.clone())
                    .tooltip(move |_, cx| hint(path.clone(), cx)),
            )
            .child(
                div()
                    .text_color(rgb(c.done))
                    .child(format!("+{}", self.patch.added)),
            )
            .child(
                div()
                    .text_color(rgb(c.error))
                    .child(format!("-{}", self.patch.removed)),
            );
        let attribution = div()
            .flex()
            .gap(SM)
            .px(MD)
            .pb(SM)
            .text_color(rgb(c.muted))
            .child(self.provenance())
            .when(self.no_preimage, |d| d.child("· No preimage"));
        let mut card = div()
            .id(("inline-diff", Rc::as_ptr(&self.page) as usize))
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .rounded(RADIUS)
            .border_1()
            .border_color(rgb(c.edge))
            .bg(rgb(c.surface))
            .overflow_hidden()
            .text_size(CAPTION)
            .line_height(LINE)
            .child(title)
            .child(attribution);
        if self.patch.rows.is_empty() {
            return card.child(
                div()
                    .px(MD)
                    .pb(SM)
                    .text_color(rgb(c.faint))
                    .child(self.empty_note()),
            );
        }

        let page = self.page.get();
        let shown = self.patch.visible(page);
        let body = div()
            .id("patch")
            .w_full()
            .min_w_0()
            .py(XS)
            .flex()
            .flex_col()
            .items_start()
            .bg(rgb(c.canvas))
            .border_t_1()
            .border_color(rgb(c.edge))
            .overflow_x_scroll()
            .children(shown.clone().map(|i| self.patch.render_row(i, c)));
        card = card.child(body);
        let count = self.patch.rows.len();
        if count > PREVIEW_ROWS {
            let mut nav = div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(XS)
                .px(XS)
                .py(XS);
            if let Some(page) = page {
                nav = nav
                    .child(self.button("Collapse", None, c))
                    .when(page > 0, |d| {
                        d.child(self.button("Previous", Some(page - 1), c))
                    })
                    .when(shown.end < count, |d| {
                        d.child(self.button("Next", Some(page + 1), c))
                    })
                    .child(div().px(XS).text_color(rgb(c.faint)).child(format!(
                        "Page {} of {}",
                        page + 1,
                        count.div_ceil(PAGE_ROWS)
                    )));
            } else {
                nav = nav.child(self.button("Expand patch", Some(shown.start / PAGE_ROWS), c));
            }
            card = card.child(nav);
        }
        card
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn separated_changes_keep_repeated_context_in_order() {
        let patch = Patch::compare("a\nold\nr\nr\nmid\nr\nx\n", "a\nnew\nr\nr\nmid\nr\ny\n");
        let edits: Vec<_> = patch
            .rows
            .iter()
            .enumerate()
            .map(|(i, r)| (r.sign, patch.text(i)))
            .collect();
        use Sign::*;
        assert_eq!(
            edits,
            [
                (Context, "a"),
                (Remove, "old"),
                (Add, "new"),
                (Context, "r"),
                (Context, "r"),
                (Context, "mid"),
                (Context, "r"),
                (Remove, "x"),
                (Add, "y")
            ]
        );
        assert_eq!((patch.added, patch.removed), (2, 2));
    }

    #[test]
    fn newline_changes_and_blank_lines_are_visible_edits() {
        let patch = Patch::compare("x\r\n\r\ny", "x\n\ny\n");
        let rows: Vec<_> = patch
            .rows
            .iter()
            .enumerate()
            .map(|(i, r)| (r.sign, patch.text(i), r.ending))
            .collect();
        assert_eq!(
            rows,
            [
                (Sign::Remove, "x", Ending::Crlf),
                (Sign::Remove, "", Ending::Crlf),
                (Sign::Remove, "y", Ending::None),
                (Sign::Add, "x", Ending::Lf),
                (Sign::Add, "", Ending::Lf),
                (Sign::Add, "y", Ending::Lf),
            ]
        );
        assert_ne!(Ending::Crlf.label(), Ending::Lf.label());
        assert_ne!(Ending::None.label(), Ending::Lf.label());
    }

    #[test]
    fn empty_file_is_not_a_blank_line_or_a_missing_preimage() {
        let new = DiffCard::new("p", None, "", false);
        let unchanged = DiffCard::new("p", Some(""), "", true);
        assert_eq!(new.provenance(), "Proposed");
        assert_eq!(unchanged.provenance(), "Written by host");
        assert_ne!(new.empty_note(), unchanged.empty_note());
        assert!(new.patch.rows.is_empty() && unchanged.patch.rows.is_empty());
        let erased = Patch::compare("\n", "");
        assert_eq!((erased.added, erased.removed), (0, 1));
        assert_eq!(erased.text(0), "");
        assert_eq!(erased.rows[0].ending, Ending::Lf);
        assert!(Patch::compare("same\r\n", "same\r\n").rows.is_empty());
    }

    #[test]
    fn large_patch_previews_change_and_pages_through_all_unicode_fragments() {
        let prefix = "same\n".repeat(PAGE_ROWS * 2);
        let long = format!("a{}", "𝛼".repeat(FRAGMENT_BYTES * PAGE_ROWS));
        let patch = Patch::compare(&format!("{prefix}old\n"), &format!("{prefix}{long}"));
        assert_eq!((patch.added, patch.removed), (1, 1));
        let preview = patch.visible(None);
        assert!(preview.contains(&(PAGE_ROWS * 2)) && preview.len() <= PREVIEW_ROWS);
        let mut added = String::new();
        for page in 0..patch.rows.len().div_ceil(PAGE_ROWS) {
            let shown = patch.visible(Some(page));
            assert!(shown.len() <= PAGE_ROWS);
            for i in shown {
                assert!(patch.text(i).len() <= FRAGMENT_BYTES);
                if patch.rows[i].sign == Sign::Add {
                    added.push_str(patch.text(i));
                }
            }
        }
        assert_eq!(added, long);
        assert_eq!(patch.rows.last().unwrap().ending, Ending::None);
    }
}
