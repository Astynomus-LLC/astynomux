mod graphics;

use std::{collections::VecDeque, fmt, mem};

use anyhow::{Context, Result, bail, ensure};
use astynomux_core::{
    MAX_SCROLLBACK_LINES,
    protocol::{Frame, ProtocolError, Reply, Request},
};
use tokio::{sync::watch, time};

use crate::{
    DaemonClient, Row, Size,
    connection::{RECONNECT_DELAY, receive, recoverable},
};

/// A borrowed `Ready` value is a complete cut, never an unapplied frame delta.
/// Keep watch borrows short and don't hold them across an await.
#[derive(Debug)]
pub enum PaneView {
    Connecting,
    Ready(Grid),
    Unavailable(String),
    Ended,
}

#[derive(Debug)]
pub struct Grid {
    /// Local to a `watch_pane` call; changes on each fresh attachment even if
    /// the UI skipped the intervening `Unavailable` notification.
    pub generation: u64,
    pub cols: u16,
    pub rows: u16,
    pub revision: u64,
    pub history_start: u64,
    pub history: VecDeque<Row>,
    pub screen: Vec<Row>,
    pub cursor: (u16, u16),
    pub cursor_visible: bool,
    pub bracketed_paste: bool,
    pub keyboard_flags: u8,
    pub placements: Vec<crate::Placement>,
    pub images: std::collections::BTreeMap<u64, std::sync::Arc<crate::GraphicImage>>,
}

impl Grid {
    /// Absolute ID immediately after retained history: the live screen's top.
    pub fn history_end(&self) -> u64 {
        self.history_start + self.history.len() as u64
    }
}

// Explicit daemon rejections and incompatible versions are terminal. A bad
// frame is different: the protocol calls for reattachment at a fresh cut.
// Budget *attachments*, not consecutive frames: a peer might send a valid
// snapshot and then a bad splice on every connection.
const MAX_INVALID_STREAMS: u8 = 3;

#[derive(Debug)]
struct InvalidStream;

impl fmt::Display for InvalidStream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("invalid terminal stream")
    }
}

fn invalid_stream(error: &anyhow::Error) -> bool {
    error.is::<InvalidStream>()
        || error
            .downcast_ref::<ProtocolError>()
            .is_some_and(|e| e.code == "invalid_message")
}

impl DaemonClient {
    /// Follow this exact pane on a dedicated socket. Losing the last receiver
    /// closes only this view, even during a partial read or reconnect backoff.
    /// Recoverable disconnects retry after one second. A malformed stream
    /// gets a fresh attach; the third malformed stream in this watch is terminal.
    pub async fn watch_pane(
        &self,
        session: u64,
        pane: u64,
        updates: &watch::Sender<PaneView>,
    ) -> Result<()> {
        updates.send_if_modified(|view| {
            if matches!(view, PaneView::Connecting) {
                return false;
            }
            *view = PaneView::Connecting;
            true
        });
        let follow = async {
            let mut generation = 0;
            let mut invalid = 0;
            loop {
                let error = match self
                    .follow_pane(session, pane, updates, &mut generation)
                    .await
                {
                    Ok(()) => return Ok(()), // ended: never reattach to another generation
                    Err(e) => e.context(format!("watch session {session} pane {pane}")),
                };
                let retry = if recoverable(&error) {
                    true
                } else if invalid_stream(&error) {
                    invalid += 1;
                    invalid < MAX_INVALID_STREAMS
                } else {
                    false
                };
                let reason = format!("{error:#}");
                updates.send_if_modified(|view| {
                    if matches!(view, PaneView::Unavailable(old) if *old == reason) {
                        return false;
                    }
                    *view = PaneView::Unavailable(reason);
                    true
                });
                if !retry {
                    return Err(error);
                }
                time::sleep(RECONNECT_DELAY).await;
            }
        };
        // Cancelling the read is safe because this drops its socket and buffer
        // together. Never race a partial frame against a timer and reuse it.
        tokio::select! {
            biased;
            _ = updates.closed() => Ok(()),
            result = follow => result,
        }
    }

    async fn follow_pane(
        &self,
        session: u64,
        pane: u64,
        updates: &watch::Sender<PaneView>,
        generation: &mut u64,
    ) -> Result<()> {
        let (mut reader, mut reply) = self
            .open(Request::Attach {
                session,
                pane: Some(pane),
                graphics: true,
            })
            .await?;
        let new_generation = *generation + 1;
        loop {
            match reply {
                Reply::Frame { frame } => {
                    let first = *generation != new_generation;
                    publish(updates, session, pane, new_generation, first, frame)
                        .context(InvalidStream)?;
                    *generation = new_generation;
                }
                Reply::Ended => {
                    updates.send_replace(PaneView::Ended);
                    return Ok(());
                }
                _ => {
                    return Err(anyhow::anyhow!("expected frame or ended on attachment")
                        .context(InvalidStream));
                }
            }
            reply = receive(&mut reader).await?;
        }
    }
}

fn spans_fit(cols: u16, mut spans: impl Iterator<Item = (u16, u16)>) -> bool {
    let mut previous_end = 0;
    spans.all(|(start, end)| {
        let valid = previous_end <= start && start < end && end <= cols;
        previous_end = end;
        valid
    })
}

fn row_fits(row: &Row, cols: u16) -> bool {
    let width = usize::from(cols);
    // ASCII/common short rows need no Unicode scan. Column indices are
    // physical base scalars, not bytes, grapheme clusters, or glyph advances.
    (row.chars.len() <= width || row.chars.chars().count() <= width)
        && row.marks.last().is_none_or(|m| m.col < cols)
        && row.marks.windows(2).all(|w| w[0].col < w[1].col)
        && spans_fit(cols, row.styles.iter().map(|s| (s.start, s.end)))
        && spans_fit(cols, row.links.iter().map(|s| (s.start, s.end)))
}

fn publish(
    updates: &watch::Sender<PaneView>,
    session: u64,
    pane: u64,
    generation: u64,
    first: bool,
    frame: Frame,
) -> Result<()> {
    // Validate new data before taking the watch write lock. Revisions may
    // skip: history IDs, never revision arithmetic, define the kept interval.
    ensure!(
        (frame.session, frame.pane) == (session, pane),
        "frame for another pane"
    );
    Size::new(frame.cols, frame.rows)?;
    ensure!(
        frame.screen.len() == usize::from(frame.rows),
        "wrong screen row count"
    );
    ensure!(
        frame.cursor.0 < frame.cols && frame.cursor.1 < frame.rows,
        "cursor outside screen"
    );
    let start = frame.history_start;
    let from = frame.history_from;
    ensure!(
        start <= from,
        "history splice starts before retained history"
    );
    let end = from
        .checked_add(frame.history.len() as u64)
        .context("history IDs overflow")?;
    ensure!(
        end - start <= MAX_SCROLLBACK_LINES as u64,
        "history exceeds daemon scrollback limit"
    );
    ensure!(
        end.checked_add(u64::from(frame.rows - 1)).is_some(),
        "screen row IDs overflow"
    );
    ensure!(
        frame
            .history
            .iter()
            .chain(&frame.screen)
            .all(|r| row_fits(r, frame.cols)),
        "row outside frame dimensions or spans out of order"
    );
    ensure!(
        frame.placements.is_sorted_by_key(|p| (p.z, p.image)),
        "image placements out of paint order"
    );

    let mut result = Ok(());
    updates.send_if_modified(|view| {
        result = splice(view, frame, first, generation);
        result.is_ok()
    });
    result
}

fn splice(view: &mut PaneView, frame: Frame, first: bool, generation: u64) -> Result<()> {
    let start = frame.history_start;
    let from = frame.history_from;
    let previous = match (&*view, first) {
        (PaneView::Ready(old), false) => Some(&old.images),
        _ => None,
    };
    let images = graphics::resolve(&frame.placements, frame.images, previous)?;
    let history = if first {
        ensure!(start == from, "first frame omitted retained history");
        frame.history.into()
    } else {
        let PaneView::Ready(old) = view else {
            bail!("missing preceding frame")
        };
        ensure!(generation == old.generation, "lost attachment history");
        ensure!(
            start >= old.history_start,
            "retained history moved backwards"
        );
        if start == from {
            // Rollover, reflow, clearing, or any other complete replacement.
            // Vec -> VecDeque adopts the incoming allocation, even for a full ring.
            frame.history.into()
        } else {
            ensure!(from <= old.history_end(), "gap in retained history");
            let evict = (start - old.history_start) as usize;
            let keep = (from - start) as usize;
            if frame.cols < old.cols {
                ensure!(
                    old.history
                        .range(evict..evict + keep)
                        .all(|r| row_fits(r, frame.cols)),
                    "retained history no longer fits resized pane"
                );
            }
            let mut retained = mem::take(&mut old.history);
            retained.drain(..evict);
            retained.truncate(keep);
            retained.extend(frame.history);
            retained
        }
    };
    *view = PaneView::Ready(Grid {
        generation,
        cols: frame.cols,
        rows: frame.rows,
        revision: frame.revision,
        history_start: start,
        history,
        screen: frame.screen,
        cursor: frame.cursor,
        cursor_visible: frame.cursor_visible,
        bracketed_paste: frame.bracketed_paste,
        keyboard_flags: frame.keyboard_flags,
        placements: frame.placements,
        images,
    });
    Ok(())
}

#[cfg(test)]
mod tests;
