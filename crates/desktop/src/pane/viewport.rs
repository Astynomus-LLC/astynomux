use astynomux_client::Grid;

#[derive(Clone, Copy)]
pub(super) struct History {
    stream: u64,
    first: u64,
    live: u64,
}

impl From<&Grid> for History {
    fn from(grid: &Grid) -> Self {
        Self {
            stream: grid.generation,
            first: grid.history_start,
            live: grid.history_end(),
        }
    }
}

#[derive(Default, Clone, Copy)]
pub(super) struct Viewport {
    stream: Option<u64>,
    anchor: Option<u64>,
    fraction: f32,
}

impl Viewport {
    pub(super) fn top(&mut self, history: History) -> u64 {
        if self.stream != Some(history.stream) {
            // This viewport belongs to one pane. Reattach replaces its data,
            // not the reader's position within the retained physical rows.
            self.stream = Some(history.stream);
            self.fraction = 0.;
        }
        let top = self
            .anchor
            .unwrap_or(history.live)
            .clamp(history.first, history.live);
        self.anchor = (top < history.live).then_some(top);
        top
    }

    // Positive wheel deltas move towards older rows. Keep the sub-line remainder
    // for precision trackpads, but never accumulate motion beyond either edge.
    pub(super) fn scroll(&mut self, lines: f32, history: History) -> bool {
        let old = self.top(history);
        if (old == history.first && lines > 0.) || (old == history.live && lines < 0.) {
            self.fraction = 0.;
            return false;
        }
        let movement = lines + self.fraction;
        let integral = movement.trunc();
        let new = if integral >= 0. {
            old.saturating_sub(integral as u64).max(history.first)
        } else {
            old.saturating_add((-integral) as u64).min(history.live)
        };
        self.fraction =
            if (new == history.first && movement > 0.) || (new == history.live && movement < 0.) {
                0.
            } else {
                movement.fract()
            };
        self.anchor = (new < history.live).then_some(new);
        old != new
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stationary_while_output_arrives_until_evicted_then_follow_only_at_bottom() {
        let history = |first, live| History {
            stream: 1,
            first,
            live,
        };
        let mut v = Viewport::default();
        v.scroll(8., history(90, 100));
        assert_eq!(v.top(history(90, 104)), 92);
        assert_eq!(v.top(history(96, 110)), 96);
        v.scroll(-13., history(96, 110));
        assert_eq!(v.top(history(96, 114)), 109);
        v.scroll(-5., history(96, 114));
        assert_eq!(v.top(history(100, 130)), 130);
    }

    #[test]
    fn reattach_preserves_the_reading_anchor_but_not_a_partial_wheel_gesture() {
        let h = History {
            stream: 3,
            first: 50,
            live: 60,
        };
        let mut v = Viewport::default();
        assert!(!v.scroll(0.625, h));
        assert!(v.scroll(0.875, h));
        assert_eq!(v.top(h), 59);
        let h = History {
            stream: 4,
            live: 68,
            ..h
        };
        assert_eq!(v.top(h), 59);
        assert!(!v.scroll(0.625, h));
        assert_eq!(v.top(History { first: 64, ..h }), 64);
    }
}
