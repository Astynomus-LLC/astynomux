use std::{collections::HashMap, ops::Range};

use super::*;
use crate::task_source::github::Comment;

pub(super) struct FileRow {
    pub path: String,
    pub local: Option<usize>,
    pub reviews: Vec<usize>,
}

// Review locations describe the published PR, not necessarily these working
// bytes. Keep LEFT/RIGHT, outdated and file-level comments beside the file,
// rather than pretending that their line numbers index the dirty worktree.
fn file_rows(diff: Option<&Diff>, comments: &[Comment]) -> Vec<FileRow> {
    let mut rows = Vec::new();
    let mut paths = HashMap::new();
    if let Some(diff) = diff {
        for (i, f) in diff.files.iter().enumerate() {
            paths.insert(f.path.as_str(), i);
            rows.push(FileRow {
                path: f.path.clone(),
                local: Some(i),
                reviews: Vec::new(),
            });
        }
        for (i, f) in diff.files.iter().enumerate() {
            if let Some(old) = &f.old_path {
                paths.entry(old).or_insert(i);
            }
        }
    }
    for (i, comment) in comments.iter().enumerate() {
        let n = *paths.entry(comment.path.as_str()).or_insert_with(|| {
            rows.push(FileRow {
                path: comment.path.clone(),
                local: None,
                reviews: Vec::new(),
            });
            rows.len() - 1
        });
        rows[n].reviews.push(i);
    }
    rows
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Tone {
    Meta,
    Hunk,
    Add,
    Remove,
    Context,
}

pub(super) struct Patch {
    text: String,
    pub lines: Vec<(Range<usize>, Tone)>,
}

impl Patch {
    pub fn new(text: String) -> Self {
        let mut lines = Vec::new();
        let mut offset = 0;
        let mut in_hunk = false;
        for line in text.split_inclusive('\n') {
            let end = offset + line.len();
            let value = line.trim_end_matches(['\n', '\r']);
            let kind = if value.starts_with("@@ ") || value.starts_with("@@@ ") {
                if !in_hunk {
                    lines.clear();
                }
                in_hunk = true;
                Tone::Hunk
            } else if !in_hunk {
                Tone::Meta
            } else if value.starts_with('+') {
                Tone::Add
            } else if value.starts_with('-') {
                Tone::Remove
            } else if value.starts_with(' ') {
                Tone::Context
            } else {
                Tone::Meta
            };
            lines.push((offset..offset + value.len(), kind));
            offset = end;
        }
        Self { text, lines }
    }
    pub fn line(&self, i: usize) -> (&str, Tone) {
        let (range, kind) = &self.lines[i];
        (&self.text[range.clone()], *kind)
    }
}

impl TaskSurface {
    pub(super) fn comments(&self) -> &[Comment] {
        self.host
            .as_ref()
            .and_then(|r| r.as_ref().ok())
            .and_then(|h| h.comments.as_deref().ok())
            .unwrap_or_default()
    }

    pub(super) fn reindex(&mut self, new_diff: bool, cx: &mut Context<Self>) {
        let rows = file_rows(
            self.diff.as_ref().and_then(|r| r.as_ref().ok()),
            self.comments(),
        );
        let next = self
            .preferred
            .as_deref()
            .and_then(|p| rows.iter().position(|r| r.path == p))
            .or_else(|| (!rows.is_empty()).then_some(0));
        let before = self.selected.and_then(|i| self.files.get(i));
        let after = next.map(|i| &rows[i]);
        let reload =
            new_diff || before.map(|r| (&r.path, r.local)) != after.map(|r| (&r.path, r.local));
        if self.files.len() != rows.len() {
            let scroll = self.file_list.logical_scroll_top();
            self.file_list.reset(rows.len());
            self.file_list.scroll_to(scroll);
        }
        self.files = rows;
        self.selected = next;
        if reload {
            self.load_patch(cx);
        } else {
            self.layout_details(true);
        }
    }

    pub(super) fn choose(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.selected == Some(index) {
            return;
        }
        self.preferred = Some(self.files[index].path.clone());
        self.selected = Some(index);
        self.load_patch(cx);
        cx.notify();
    }

    fn load_patch(&mut self, cx: &mut Context<Self>) {
        self.patch_job = None;
        self.patch = None;
        self.layout_details(false);
        let Some(local) = self.selected.and_then(|i| self.files[i].local) else {
            return;
        };
        let (Some(Ok((checkout, _))), Some(Ok(diff))) = (&self.source, &self.diff) else {
            return;
        };
        let (checkout, base, file) = (
            checkout.clone(),
            diff.base.clone(),
            diff.files[local].clone(),
        );
        self.patch_job = Some(self.read(
            cx,
            async move { Ok(Patch::new(git::patch(&checkout, &base, &file).await?)) },
            |this, patch, _| {
                this.patch = Some(patch);
                this.layout_details(false);
            },
        ));
    }

    fn layout_details(&mut self, preserve: bool) {
        let count = self.selected.map_or(0, |i| {
            self.files[i].reviews.len()
                + self
                    .patch
                    .as_ref()
                    .and_then(|p| p.as_ref().ok())
                    .map_or(1, |p| p.lines.len().max(1))
        });
        let top = self.detail_list.logical_scroll_top();
        self.detail_list.reset(count);
        if preserve && top.item_ix < count {
            self.detail_list.scroll_to(top);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn review_of_a_file_no_longer_changed_remains_navigable() {
        let mut c = Comment {
            path: "renamed.txt".into(),
            side: "LEFT".into(),
            line: Some(3),
            outdated: true,
            author: "reviewer".into(),
            body: "Keep this".into(),
        };
        let first = c.clone();
        c.line = None;
        let rows = file_rows(None, &[first, c]);
        assert_eq!(rows[0].path, "renamed.txt");
        assert_eq!(rows[0].local, None);
        assert_eq!(rows[0].reviews, [0, 1]);
    }

    #[test]
    fn hunk_content_that_looks_like_a_file_header_keeps_its_change_color() {
        let p = Patch::new("--- a/f\n+++ b/f\n@@ -1 +1 @@\n--- old\n+++ new\n".into());
        assert_eq!(p.line(0), ("@@ -1 +1 @@", Tone::Hunk));
        assert_eq!(p.line(1), ("--- old", Tone::Remove));
        assert_eq!(p.line(2), ("+++ new", Tone::Add));
        let binary = Patch::new("Binary files differ".into());
        assert_eq!(binary.line(0), ("Binary files differ", Tone::Meta));
    }
}
