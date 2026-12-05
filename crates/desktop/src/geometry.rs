//! The daemon tiles in cells, not pixels. Inter-pane trim lives at split boundaries;
//! it never takes a cell away from a terminal or becomes a second layout tree.
use anyhow::{Result, ensure};
use astynomux_client::{AgentState, Layout, PaneMode, Rect, SessionDetails, Size};
use astynomux_plugins::window_config::Flow;
use gpui::{Bounds, Pixels, Point, SharedString, point, px, size};
use std::path::Path;

use crate::chrome::{HAIR, HEADER, SIDEBAR, SM};

/// Border and terminal padding on both sides, plus the pane header.
/// The inter-frame gutter is separate: there is none after the last band.
fn frame_trim() -> gpui::Size<Pixels> {
    let sides = (HAIR + SM) * 2.;
    size(sides, sides + HEADER)
}

pub(super) fn sidebar_width(window_width: Pixels) -> Pixels {
    (window_width * 0.28).min(SIDEBAR)
}

/// One allocation drives the dock widgets, terminal Fit/reveal and the PTY
/// size requested at creation. Order and sidebar edge do not change the budget.
pub(super) struct SlotSizes {
    pub grid: gpui::Size<Pixels>,
    pub panels: Pixels,
    pub browser: Pixels,
}

impl SlotSizes {
    pub fn new(room: gpui::Size<Pixels>, axis: Flow, panels: bool, browser: bool) -> Self {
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
        }
    }
}

// The same usable rectangle drives initial sizing, Fit, and revealing a tile.
fn canvas_room(viewport: gpui::Size<Pixels>) -> gpui::Size<Pixels> {
    size(
        (viewport.width - SM * 2.).max(px(0.)),
        (viewport.height - SM * 2.).max(px(0.)),
    )
}

pub(super) fn reveal_offset(
    viewport: gpui::Size<Pixels>,
    tile: Bounds<Pixels>,
    offset: Point<Pixels>,
) -> Point<Pixels> {
    let room = canvas_room(viewport);
    // Scroll just enough to show the whole tile (or, for an oversized tile,
    // fill the viewport with it). GPUI offsets are negative scroll positions.
    let axis = |offset: Pixels, start: Pixels, end: Pixels, room: Pixels| {
        let far = end - room;
        -(-offset).clamp(start.min(far), start.max(far))
    };
    point(
        axis(offset.x, tile.left(), tile.right(), room.width),
        axis(offset.y, tile.top(), tile.bottom(), room.height),
    )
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
    xs: Vec<u16>,
    ys: Vec<u16>,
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
        let cuts = |extent, coordinate: fn(Rect) -> u16| {
            let mut cuts: Vec<u16> = tiles.iter().map(|t| coordinate(t.rect)).collect();
            cuts.push(extent);
            cuts.sort_unstable();
            cuts.dedup();
            cuts
        };
        Self {
            xs: cuts(size.cols(), |r| r.x),
            ys: cuts(size.rows(), |r| r.y),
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

    /// Reuse the same cell endpoints for both sides of each split. A spanning
    /// pane has a little slack beyond its last cell, not stretched glyphs.
    pub fn bounds(&self, rect: Rect, cell: gpui::Size<Pixels>) -> Bounds<Pixels> {
        let trim = frame_trim();
        let edge = |n, cuts: &[u16], unit: Pixels, trim: Pixels| {
            unit * f32::from(n) + (trim + SM) * cuts.partition_point(|&cut| cut < n) as f32
        };
        let x = edge(rect.x, &self.xs, cell.width, trim.width);
        let y = edge(rect.y, &self.ys, cell.height, trim.height);
        Bounds::new(
            point(x, y),
            size(
                edge(rect.x + rect.size.cols(), &self.xs, cell.width, trim.width) - x - SM,
                edge(
                    rect.y + rect.size.rows(),
                    &self.ys,
                    cell.height,
                    trim.height,
                ) - y
                    - SM,
            ),
        )
    }

    pub fn canvas(&self, cell: gpui::Size<Pixels>) -> gpui::Size<Pixels> {
        let trim = frame_trim();
        size(
            cell.width * f32::from(self.size.cols()) + band_trim(trim.width, self.xs.len() - 1),
            cell.height * f32::from(self.size.rows()) + band_trim(trim.height, self.ys.len() - 1),
        )
    }

    pub fn fit_leaf(
        &self,
        viewport: gpui::Size<Pixels>,
        cell: gpui::Size<Pixels>,
    ) -> Result<(u64, Size)> {
        let (cols, rows) = cell_budget(viewport, cell, self.xs.len() - 1, self.ys.len() - 1);
        let first = &self.tiles[0];
        let old = first.rect.size;
        // The first leaf is the floor child at every split: old=floor(root / 2^depth).
        // Resize changes root by that multiple, retaining its old remainder. Aiming
        // each leaf at a rounded pixel share would issue competing whole-canvas resizes.
        let extent = |root: u16, leaf: u16, budget: u16, minimum: u16, horizontal| -> u16 {
            let scale = 1 << (root / leaf).ilog2();
            let mut want = (budget.saturating_sub(root % scale) / scale).max(minimum);
            // A deeper sibling can hit its minimum before the first leaf. Find the
            // smallest representable canvas that still tiles, letting the view scroll.
            if want < leaf {
                let fits = |n| {
                    let total = root - (leaf - n) * scale;
                    let size = if horizontal {
                        Size::new(total, self.size.rows())
                    } else {
                        Size::new(self.size.cols(), total)
                    };
                    size.and_then(|s| self.layout.rectangles(s)).is_ok()
                };
                if !fits(want) {
                    let mut high = leaf;
                    while want < high {
                        let mid = want + (high - want) / 2;
                        if fits(mid) {
                            high = mid
                        } else {
                            want = mid + 1
                        }
                    }
                }
            }
            want
        };
        let w = extent(self.size.cols(), old.cols(), cols, 10, true);
        let h = extent(self.size.rows(), old.rows(), rows, 3, false);
        Ok((first.id, Size::for_pane(w, h)?))
    }
}

fn band_trim(trim: Pixels, count: usize) -> Pixels {
    (trim + SM) * count as f32 - SM
}

fn cell_budget(
    viewport: gpui::Size<Pixels>,
    cell: gpui::Size<Pixels>,
    nx: usize,
    ny: usize,
) -> (u16, u16) {
    let room = canvas_room(viewport);
    let trim = frame_trim();
    let span = |pixels: Pixels, unit: Pixels, trim: Pixels, bands: usize, minimum| {
        (f32::from(pixels - band_trim(trim, bands)) / f32::from(unit))
            .floor()
            .clamp(minimum, 32767.) as u16
    };
    (
        span(room.width, cell.width, trim.width, nx, 10.),
        span(room.height, cell.height, trim.height, ny, 3.),
    )
}

pub(super) fn new_session_size(
    viewport: gpui::Size<Pixels>,
    cell: gpui::Size<Pixels>,
) -> (u16, u16) {
    cell_budget(viewport, cell, 1, 1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use astynomux_client::{Axis, PaneId};

    use crate::chrome::{FOOTER, TABS};

    fn row_grid(window: gpui::Size<Pixels>, preview: bool) -> gpui::Size<Pixels> {
        SlotSizes::new(
            size(
                window.width - sidebar_width(window.width),
                window.height - TABS - FOOTER,
            ),
            Flow::Row,
            false,
            preview,
        )
        .grid
    }

    #[test]
    fn column_docks_spend_only_height_and_return_it_when_hidden() {
        let room = size(px(320.), px(500.));
        let both = SlotSizes::new(room, Flow::Column, true, true);
        assert_eq!(both.grid.width, room.width);
        assert_eq!(both.grid.height + both.panels + both.browser, room.height);
        let cell = size(px(8.), px(16.));
        let (cols, rows) = new_session_size(both.grid, cell);
        let (full_cols, full_rows) = new_session_size(room, cell);
        assert_eq!(cols, full_cols);
        assert!(rows < full_rows);
        let just_panels = SlotSizes::new(room, Flow::Column, true, false);
        assert_eq!(just_panels.grid.height, both.grid.height + both.browser);
        assert!(new_session_size(just_panels.grid, cell).1 > rows);
        assert_eq!(SlotSizes::new(room, Flow::Column, false, false).grid, room);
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
        let sheet = sheet_for(layout, 85, 24);
        let cell = size(px(8.), px(16.));
        let trim = frame_trim();
        let height = cell.height * 24. + trim.height + SM * 2. + TABS + FOOTER;
        let viewport = |w: Pixels| row_grid(size(w, height), false);
        let (id, leaf) = sheet
            .fit_leaf(
                viewport(SIDEBAR + cell.width * 80. + trim.width * 3. + SM * 4.),
                cell,
            )
            .unwrap();
        assert_eq!((id, leaf.cols(), leaf.rows()), (2, 39, 24)); // 79, not 81, total
        let (_, leaf) = sheet.fit_leaf(viewport(px(180.)), cell).unwrap();
        assert_eq!(leaf.cols(), 19); // 39 => 19 | (10 | 10)
        let a = sheet.bounds(sheet.tiles[0].rect, cell);
        let b = sheet.bounds(sheet.tiles[1].rect, cell);
        assert_eq!(a.right() + SM, b.left());
        assert_eq!(
            sheet.bounds(sheet.tiles[2].rect, cell).right(),
            sheet.canvas(cell).width
        );
    }

    #[test]
    fn narrow_sidebar_leaves_room_for_cells_and_reveals_an_offscreen_tile() {
        let window = size(px(500.), px(400.));
        let viewport = row_grid(window, false);
        let cell = size(px(8.), px(16.));
        assert_eq!(sidebar_width(window.width), px(140.));
        assert_eq!(new_session_size(viewport, cell), (40, 16));
        // Opening the dock fits fewer terminal columns, never fewer rows.
        let docked = row_grid(window, true);
        assert_eq!(new_session_size(docked, cell), (16, 16));

        let tile = Bounds::new(point(px(400.), px(500.)), size(px(200.), px(700.)));
        let offset = reveal_offset(viewport, tile, Point::default());
        assert_eq!(offset, point(px(-256.), px(-500.)));
        assert_eq!(reveal_offset(viewport, tile, offset), offset);
    }

    #[test]
    fn nested_vertical_tiles_keep_every_cell_and_scroll_only_below_the_minimum() {
        let layout = Layout::new(PaneId(1))
            .split(PaneId(1), Axis::Horizontal, PaneId(2))
            .unwrap()
            .split(PaneId(2), Axis::Vertical, PaneId(3))
            .unwrap()
            .split(PaneId(3), Axis::Vertical, PaneId(4))
            .unwrap();
        let sheet = sheet_for(layout.clone(), 85, 25);
        let cell = size(px(8.5), px(17.));
        for (window, preview) in [
            (size(px(1800.), px(1130.)), false),
            (size(px(900.), px(650.)), true),
            (size(px(320.), px(340.)), true),
        ] {
            let viewport = row_grid(window, preview);
            let room = canvas_room(viewport);
            let (_, first) = sheet.fit_leaf(viewport, cell).unwrap();
            // First leaf is the left half (odd column remainder), full height.
            let fitted = sheet_for(layout.clone(), first.cols() * 2 + 1, first.rows());
            let canvas = fitted.canvas(cell);
            let first = fitted.bounds(fitted.tiles[0].rect, cell);
            assert_eq!(first.bottom(), canvas.height);
            let mut y = px(0.);
            for tile in &fitted.tiles[1..] {
                let b = fitted.bounds(tile.rect, cell);
                assert_eq!(b.top(), y);
                assert_eq!(b.left(), first.right() + SM);
                assert_eq!(b.right(), canvas.width);
                assert_eq!(
                    b.size.width - (HAIR + SM) * 2.,
                    cell.width * f32::from(tile.rect.size.cols())
                );
                assert_eq!(
                    b.size.height - HEADER - (HAIR + SM) * 2.,
                    cell.height * f32::from(tile.rect.size.rows())
                );
                y = b.bottom() + SM;
            }
            assert_eq!(y - SM, canvas.height);
            if window.width == px(320.) {
                assert!(canvas.height > room.height && canvas.width > room.width);
                assert_eq!(fitted.size.rows(), 11); // 5 | (3 | 3)
            } else {
                assert!(canvas.width <= room.width && canvas.height <= room.height);
                assert!(room.width - canvas.width < cell.width * 2.);
                assert!(room.height - canvas.height < cell.height);
            }
        }
    }
}
