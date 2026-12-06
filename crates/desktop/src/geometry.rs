//! The daemon owns the cell partition. Each leaf gets that fraction of the
//! measured slot, even while a PTY resize is pending or cannot shrink further.
use anyhow::{Result, ensure};
use astynomux_client::{AgentState, Layout, PaneMode, Rect, SessionDetails, Size};
use astynomux_plugins::window_config::{AgentBoard, Flow};
use gpui::{Bounds, Pixels, SharedString, point, px, size};
use std::path::Path;

use crate::chrome::{HAIR, HEADER, RAIL, SIDEBAR, SM};

/// Per-tile terminal metrics; frame trim does not include the shared gutter.
#[derive(Clone, Copy)]
pub(super) struct FrameMetrics {
    cell: gpui::Size<Pixels>,
    trim: gpui::Size<Pixels>,
}

impl FrameMetrics {
    pub(super) fn new(cell: gpui::Size<Pixels>, footer: Pixels) -> Self {
        let sides = (HAIR + SM) * 2.;
        Self {
            cell,
            trim: size(sides, sides + HEADER + footer),
        }
    }
}

pub(super) fn rail_width(window_width: Pixels) -> Pixels {
    (window_width * 0.08).min(RAIL)
}

// Both navigation columns share the old narrow-window budget. Adding the rail
// must not push another terminal cell or browser tile outside a small window.
pub(super) fn sidebar_width(window_width: Pixels) -> Pixels {
    (window_width * 0.28 - rail_width(window_width)).min(SIDEBAR)
}

/// One allocation drives the dock widgets and the starting estimate for the PTY
/// size requested at creation. Order and sidebar edge do not change the budget.
pub(super) struct SlotSizes {
    pub grid: gpui::Size<Pixels>,
    pub panels: Pixels,
    pub browser: Pixels,
    pub board: Pixels,
}

impl SlotSizes {
    pub fn new(
        mut room: gpui::Size<Pixels>,
        axis: Flow,
        panels: bool,
        browser: bool,
        placement: AgentBoard,
    ) -> Self {
        let board = match placement {
            AgentBoard::Hidden => px(0.),
            AgentBoard::Above | AgentBoard::Below => (room.height * 0.32).min(px(224.)).round(),
        };
        room.height -= board;
        let along = match axis {
            Flow::Row => room.width,
            Flow::Column => room.height,
        };
        let panels = if panels {
            (along * 0.30).min(px(280.)).round()
        } else {
            px(0.)
        };
        let browser = if browser {
            ((along - panels) * 0.54).round()
        } else {
            px(0.)
        };
        let remaining = (along - panels - browser).max(px(0.));
        let grid = match axis {
            Flow::Row => size(remaining, room.height),
            Flow::Column => size(room.width, remaining),
        };
        Self {
            grid,
            panels,
            browser,
            board,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Tile {
    pub id: u64,
    pub mode: PaneMode,
    /// The shell remains a cell-tiled leaf even while an ACP agent is in front.
    pub launch: Option<u64>,
    pub tsp: bool,
    pub rect: Rect,
    pub title: SharedString,
    pub cwd: SharedString,
    pub native_agent: bool,
    pub state: Option<AgentState>,
    pub running: bool,
}

pub(super) struct Sheet {
    pub size: Size,
    layout: Layout,
    pub tiles: Vec<Tile>,
    pub daemon_focus: u64,
}

impl Sheet {
    pub fn from_inspect(details: SessionDetails) -> Result<Self> {
        let size = Size::for_pane(details.cols, details.rows)?;
        let rects = details.layout.rectangles(size)?;
        ensure!(
            rects.len() == details.panes.len(),
            "pane metadata does not match layout"
        );
        let mut tiles = Vec::with_capacity(rects.len());
        for ((id, rect), pane) in rects.into_iter().zip(details.panes) {
            ensure!(id.0 == pane.metadata.id, "unexpected pane in layout order");
            let meta = pane.metadata;
            let launch = pane.foreground.as_ref().map(|f| f.id);
            let mode = pane.foreground.as_ref().map_or(meta.mode, |f| f.mode);
            let native_agent = launch.is_some() || meta.adapter.is_some() || mode == PaneMode::Acp;
            let (harness, cwd) = match pane.foreground {
                Some(f) => (Some(f.harness), f.cwd),
                None => (meta.adapter, meta.cwd),
            };
            let title = harness.map_or_else(
                || match meta.command.first() {
                    Some(argv0) => Path::new(argv0)
                        .file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or(argv0)
                        .to_owned()
                        .into(),
                    None if meta.default_shell => SharedString::from("Shell"),
                    None => SharedString::from("Terminal"),
                },
                SharedString::from,
            );
            tiles.push(Tile {
                id: id.0,
                mode,
                launch,
                tsp: if launch.is_some() {
                    mode == PaneMode::Terminal
                } else {
                    meta.tsp
                },
                rect,
                title,
                cwd: cwd.display().to_string().into(),
                native_agent,
                state: pane.agent.as_ref().map(|event| event.state),
                running: pane.running,
            });
        }
        Ok(Self::new(size, details.layout, tiles, details.info.pane))
    }

    fn new(size: Size, layout: Layout, tiles: Vec<Tile>, daemon_focus: u64) -> Self {
        Self {
            size,
            layout,
            tiles,
            daemon_focus,
        }
    }

    pub fn same_view(&self, other: &Self) -> bool {
        self.size == other.size
            && self.tiles == other.tiles
            && self.daemon_focus == other.daemon_focus
    }

    /// Protocol 1.5 stdio sessions have exactly one leaf and no cell grid.
    pub fn stdio(&self) -> bool {
        matches!(self.tiles.as_slice(), [tile] if tile.mode == PaneMode::Acp && tile.launch.is_none())
    }

    pub fn tile(&self, id: u64) -> Option<&Tile> {
        self.tiles.iter().find(|t| t.id == id)
    }

    /// Relative edges, not a canvas of absolute terminal pixels. Adjacent tiles
    /// resolve the same edge in GPUI even before their new PTY sizes arrive.
    pub fn shares(&self, rect: Rect) -> Bounds<f32> {
        let x = |n| f32::from(n) / f32::from(self.size.cols());
        let y = |n| f32::from(n) / f32::from(self.size.rows());
        Bounds::from_corners(
            point(x(rect.x), y(rect.y)),
            point(x(rect.x + rect.size.cols()), y(rect.y + rect.size.rows())),
        )
    }

    pub fn fit_leaf(
        &self,
        viewport: gpui::Size<Pixels>,
        metrics: FrameMetrics,
    ) -> Result<(u64, Size)> {
        let first = &self.tiles[0];
        let (cols, rows) = new_session_size(viewport, metrics);
        if self.tiles.len() == 1 {
            return Ok((first.id, Size::for_pane(cols, rows)?));
        }

        // Resizing the first (floor) leaf by one cell changes the root by its
        // power-of-two split depth. Keep the daemon's remainder, and check every
        // sibling: a deeper leaf may run out of pixels or reach 10×3 first.
        let fit = |horizontal, root: u16, leaf: u16, budget: u16, other: u16| {
            let scale = 1 << (root / leaf).ilog2();
            let remainder = root % scale;
            let (room, unit, trim, minimum) = if horizontal {
                (viewport.width, metrics.cell.width, metrics.trim.width, 10)
            } else {
                (viewport.height, metrics.cell.height, metrics.trim.height, 3)
            };
            let mut low = minimum;
            let target = minimum.max(budget.saturating_sub(remainder) / scale);
            let mut high = leaf.max(target);
            let mut initial = Some(target);
            let mut best = None;
            let mut smallest = leaf;
            while low <= high {
                let n = initial.take().unwrap_or_else(|| low + (high - low) / 2);
                let total = n * scale + remainder;
                let canvas = if horizontal {
                    Size::new(total, other)
                } else {
                    Size::new(other, total)
                };
                let Ok(canvas) = canvas else {
                    high = n - 1; // shared canvas exceeds the daemon's cell limit
                    continue;
                };
                let Ok(rects) = self.layout.rectangles(canvas) else {
                    low = n + 1; // a leaf would be below the daemon minimum
                    continue;
                };
                smallest = smallest.min(n);
                let fits = rects.iter().all(|(_, r)| {
                    let cells = f32::from(if horizontal {
                        r.size.cols()
                    } else {
                        r.size.rows()
                    });
                    // Half a gutter around the grid and around each tile. GPUI
                    // rounds tile edges, so only count fully available pixels.
                    ((room - SM) * (cells / f32::from(total))).floor() >= unit * cells + trim + SM
                });
                if fits {
                    best = Some(n);
                    if n >= target {
                        break;
                    }
                    low = n + 1;
                } else {
                    high = n - 1;
                }
            }
            let n = best.unwrap_or(smallest);
            (n, n * scale + remainder)
        };
        let old = first.rect.size;
        let (w, fitted_cols) = fit(true, self.size.cols(), old.cols(), cols, self.size.rows());
        let (h, _) = fit(false, self.size.rows(), old.rows(), rows, fitted_cols);
        Ok((first.id, Size::for_pane(w, h)?))
    }
}

pub(super) fn new_session_size(viewport: gpui::Size<Pixels>, metrics: FrameMetrics) -> (u16, u16) {
    let span = |room: Pixels, trim: Pixels, cell: Pixels, minimum| {
        ((room - SM * 2. - trim) / cell)
            .floor()
            .clamp(minimum, 32767.) as u16
    };
    let cols = span(viewport.width, metrics.trim.width, metrics.cell.width, 10.);
    let rows = span(
        viewport.height,
        metrics.trim.height,
        metrics.cell.height,
        3.,
    );
    (
        cols,
        u32::from(rows).min((1024 * 1024) / u32::from(cols)) as u16,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use astynomux_client::{Axis, PaneId};

    use crate::chrome::{FOOTER, TABS};

    fn row_grid(window: gpui::Size<Pixels>, preview: bool) -> gpui::Size<Pixels> {
        SlotSizes::new(
            size(
                window.width - rail_width(window.width) - sidebar_width(window.width),
                window.height - TABS - FOOTER,
            ),
            Flow::Row,
            false,
            preview,
            AgentBoard::Hidden,
        )
        .grid
    }

    #[test]
    fn column_docks_spend_only_height_and_return_it_when_hidden() {
        let room = size(px(320.), px(500.));
        let both = SlotSizes::new(room, Flow::Column, true, true, AgentBoard::Hidden);
        assert_eq!(both.grid.width, room.width);
        assert_eq!(both.grid.height + both.panels + both.browser, room.height);
        let metrics = FrameMetrics::new(size(px(8.), px(16.)), px(0.));
        let (cols, rows) = new_session_size(both.grid, metrics);
        let (full_cols, full_rows) = new_session_size(room, metrics);
        assert_eq!(cols, full_cols);
        assert!(rows < full_rows);
        let just_panels = SlotSizes::new(room, Flow::Column, true, false, AgentBoard::Hidden);
        assert_eq!(just_panels.grid.height, both.grid.height + both.browser);
        assert!(new_session_size(just_panels.grid, metrics).1 > rows);
        assert_eq!(
            SlotSizes::new(room, Flow::Column, false, false, AgentBoard::Hidden).grid,
            room
        );
    }

    fn sheet_for(layout: Layout, cols: u16, rows: u16) -> Sheet {
        let size = Size::new(cols, rows).unwrap();
        let tiles = layout
            .rectangles(size)
            .unwrap()
            .into_iter()
            .map(|(id, rect)| Tile {
                id: id.0,
                mode: PaneMode::Terminal,
                launch: None,
                tsp: false,
                rect,
                title: "sh".into(),
                cwd: "/".into(),
                native_agent: false,
                state: None,
                running: true,
            })
            .collect();
        Sheet::new(size, layout, tiles, 2)
    }

    #[test]
    fn inspect_foreground_changes_the_surface_without_losing_cell_geometry() {
        use serde_json::{Value, json};
        let inspect = |foreground: Value| {
            Sheet::from_inspect(
                serde_json::from_value(json!({
                    "id": 1, "name": "work", "pane": 2, "created_at_ms": 0,
                    "cols": 80, "rows": 24, "layout": Layout::new(PaneId(2)),
                    "panes": [{"id": 2, "command": [], "default_shell": true, "cwd": "/",
                        "created_at_ms": 0, "running": true, "foreground": foreground}]
                }))
                .unwrap(),
            )
            .unwrap()
        };
        let base = inspect(Value::Null);
        let acp = inspect(json!({"id": 7, "mode": "acp", "harness": "codex", "cwd": "/work"}));
        let omp = inspect(json!({"id": 8, "mode": "terminal", "harness": "omp", "cwd": "/work"}));
        let again = inspect(json!({"id": 9, "mode": "terminal", "harness": "omp", "cwd": "/work"}));
        for sheet in [&acp, &omp, &again] {
            assert!(!sheet.stdio());
            assert_eq!(sheet.tiles[0].rect, base.tiles[0].rect);
            assert_eq!(sheet.tiles[0].cwd.as_ref(), "/work");
            assert!(!sheet.same_view(&base));
        }
        assert_eq!(acp.tiles[0].mode, PaneMode::Acp);
        assert_eq!(acp.tiles[0].title.as_ref(), "codex");
        assert!(omp.tiles[0].tsp);
        assert!(!base.tiles[0].tsp);
        assert!(!omp.same_view(&again));
    }

    #[test]
    fn odd_canvas_fits_once_without_clipping_or_shrinking_a_deeper_sibling_below_minimum() {
        let layout = Layout::new(PaneId(2))
            .split(PaneId(2), Axis::Horizontal, PaneId(3))
            .unwrap()
            .split(PaneId(3), Axis::Horizontal, PaneId(4))
            .unwrap();
        let sheet = sheet_for(layout.clone(), 85, 24);
        let cell = size(px(8.), px(16.));
        let metrics = FrameMetrics::new(cell, px(0.));
        let trim = metrics.trim;
        let height = cell.height * 24. + trim.height + SM * 2. + TABS + FOOTER;
        let viewport = |w: Pixels| row_grid(size(w, height), false);
        let (id, leaf) = sheet
            .fit_leaf(
                viewport(RAIL + SIDEBAR + cell.width * 80. + trim.width * 3. + SM * 4.),
                metrics,
            )
            .unwrap();
        assert_eq!((id, leaf.rows()), (2, 24));
        let fitted = sheet_for(layout, leaf.cols() * 2 + 1, leaf.rows());
        let room = viewport(RAIL + SIDEBAR + cell.width * 80. + trim.width * 3. + SM * 4.);
        for tile in &fitted.tiles {
            let width = (room.width - SM) * fitted.shares(tile.rect).size.width - trim.width - SM;
            assert!(width >= cell.width * f32::from(tile.rect.size.cols()));
        }
        let (_, leaf) = sheet.fit_leaf(viewport(px(180.)), metrics).unwrap();
        assert_eq!(leaf.cols(), 19); // 39 => 19 | (10 | 10)
    }

    #[test]
    fn narrow_sidebar_leaves_room_for_cells() {
        let window = size(px(500.), px(400.));
        let viewport = row_grid(window, false);
        let metrics = FrameMetrics::new(size(px(8.), px(16.)), px(0.));
        assert_eq!(
            rail_width(window.width) + sidebar_width(window.width),
            px(140.)
        );
        assert_eq!(new_session_size(viewport, metrics), (40, 16));
        // Opening the dock fits fewer terminal columns, never fewer rows.
        let docked = row_grid(window, true);
        assert_eq!(new_session_size(docked, metrics), (16, 16));
    }

    #[test]
    fn repeated_splits_tile_large_narrow_and_subminimum_slots_before_and_after_fit() {
        for (window, preview, footer) in [
            (size(px(1800.), px(1130.)), false, px(0.)),
            (size(px(900.), px(650.)), true, FOOTER),
            (size(px(320.), px(340.)), true, FOOTER),
        ] {
            let metrics = FrameMetrics::new(size(px(8.5), px(17.)), footer);
            let viewport = row_grid(window, preview);
            let mut layout = Layout::new(PaneId(1));
            for split in [
                None,
                Some((1, Axis::Horizontal, 2)),
                Some((2, Axis::Vertical, 3)),
                Some((3, Axis::Vertical, 4)),
                Some((4, Axis::Horizontal, 5)),
            ] {
                if let Some((old, axis, new)) = split {
                    layout = layout.split(PaneId(old), axis, PaneId(new)).unwrap();
                }
                // Reopen an existing (odd-sized) canvas or inspect a new split
                // before the asynchronous fit has resized the daemon.
                let sheet = sheet_for(layout.clone(), 85, 25);
                let (_, first) = sheet.fit_leaf(viewport, metrics).unwrap();
                let cols = if split.is_none() {
                    first.cols()
                } else {
                    first.cols() * 2 + 1
                };
                let fitted = sheet_for(layout.clone(), cols, first.rows());
                for view in [&sheet, &fitted] {
                    if split.is_some() {
                        let left = view.shares(view.tiles[0].rect);
                        assert_eq!(left.origin, point(0., 0.));
                        assert_eq!(left.bottom(), 1.);
                        assert!((left.right() - 0.5).abs() <= 1. / f32::from(view.size.cols()));
                    }
                    let mut covered = 0.;
                    for (i, tile) in view.tiles.iter().enumerate() {
                        let b = view.shares(tile.rect);
                        assert!(b.left() >= 0. && b.top() >= 0.);
                        assert!(b.right() <= 1.000001 && b.bottom() <= 1.000001);
                        for other in &view.tiles[..i] {
                            let o = view.shares(other.rect);
                            assert!(
                                b.left() >= o.right() - f32::EPSILON
                                    || o.left() >= b.right() - f32::EPSILON
                                    || b.top() >= o.bottom() - f32::EPSILON
                                    || o.top() >= b.bottom() - f32::EPSILON
                            );
                        }
                        covered += b.size.width * b.size.height;
                    }
                    assert!((covered - 1.).abs() < 0.000001);
                }
                if fitted.tiles.len() == 5 && window.width == px(320.) {
                    assert_eq!((fitted.size.cols(), fitted.size.rows()), (39, 11));
                    assert!(fitted.tiles.iter().any(|tile| tile.rect.size.cols() == 10));
                    assert!(fitted.tiles.iter().any(|tile| tile.rect.size.rows() == 3));
                }
                assert_eq!(fitted.fit_leaf(viewport, metrics).unwrap().1, first);
            }
        }
    }
}
