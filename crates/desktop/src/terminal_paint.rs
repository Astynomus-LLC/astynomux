//! Native painting of absolute physical columns. The daemon has already decided
//! where to wrap, which cells are wide, and which marks belong to each base.
mod box_drawing;
mod graphics;
mod style;

use std::sync::Arc;

use crate::chrome::{FAMILY, MONO, TERMINAL_CURSOR as CURSOR, XXS};
use astynomux_client::{Grid, Row, Style};
use gpui::{
    App, BorderStyle, Bounds, ContentMask, Hsla, LineLayout, Pixels, Point, Size, TextRun,
    UnderlineStyle, Window, fill, font, outline, point, px, rgb, size,
};
use graphics::{ImageViewport, Pictures, layers};
use style::{BOLD, HIDDEN, ITALIC, MARGIN, SPACER, STRIKE, Underline, WIDE, colors};

pub(super) const BACKGROUND: u32 = style::BACKGROUND;

fn shape(text: &str, flags: u16, window: &Window) -> Arc<LineLayout> {
    let mut face = font(FAMILY);
    if flags & BOLD != 0 {
        face = face.bold();
    }
    if flags & ITALIC != 0 {
        face = face.italic();
    }
    let run = TextRun {
        len: text.len(),
        font: face,
        color: Hsla::default(), // Only font/length matter for layout_line.
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    window.text_system().layout_line(text, MONO, &[run], None)
}

#[derive(Clone, Copy)]
struct Metrics {
    cell: Size<Pixels>,
    baseline: Pixels,
}

fn metrics(window: &Window) -> Metrics {
    let sample = shape("0", 0, window);
    let scale = window.scale_factor();
    let snap = |v: Pixels| (v * scale).round() / scale;
    let height = snap(sample.ascent + sample.descent + XXS);
    Metrics {
        cell: size(snap(sample.width), height),
        baseline: snap((height + sample.ascent - sample.descent) / 2.),
    }
}

pub(super) fn cell_size(window: &Window) -> Size<Pixels> {
    metrics(window).cell
}

struct CellGlyph<'a> {
    col: u16,
    width: u16,
    base: char,
    marks: &'a str,
    style: Style,
}

fn safe(c: char) -> char {
    match c {
        '\t' => ' ',
        c if c.is_control() => '\u{fffd}',
        c => c,
    }
}

fn glyphs(row: &Row, cols: u16, mut visit: impl FnMut(CellGlyph<'_>)) {
    let mut bases = row.chars.chars();
    let mut marks = row.marks.iter().peekable();
    let mut runs = row.styles.iter().peekable();
    for col in 0..cols {
        let base = match bases.next() {
            Some(c) => safe(c),
            None if marks.peek().is_none() => break,
            None => ' ',
        };
        let marks = marks
            .next_if(|m| m.col == col)
            .map_or("", |m| m.text.as_str());
        if base == ' ' && marks.is_empty() {
            continue;
        }
        while runs.peek().is_some_and(|r| r.end <= col) {
            runs.next();
        }
        let style = runs
            .peek()
            .filter(|r| r.start <= col)
            .map_or_else(Style::default, |r| r.style);
        if style.flags & (SPACER | MARGIN | HIDDEN) != 0 {
            continue;
        }
        let width = if style.flags & WIDE != 0 { 2 } else { 1 };
        if width <= cols - col {
            visit(CellGlyph {
                col,
                width,
                base,
                marks,
                style,
            });
        }
    }
}

// Most terminal output repeats a small alphabet. Borrow its shaped glyphs for
// this pass; GPUI retains font layouts/atlas tiles across frames. No per-cell
// UI elements, full-screen text buffers, or cloned history rows.
struct GlyphCache {
    ascii: [[Option<Arc<LineLayout>>; 94]; 4],
    cluster: String,
}

impl GlyphCache {
    fn new() -> Self {
        Self {
            ascii: [const { [const { None }; 94] }; 4],
            cluster: String::new(),
        }
    }

    fn draw(
        &mut self,
        glyph: CellGlyph<'_>,
        bounds: Bounds<Pixels>,
        baseline: Pixels,
        ink: Hsla,
        window: &mut Window,
    ) {
        if glyph.width == 1
            && glyph.marks.is_empty()
            && let Some(rule) = box_drawing::Rule::for_char(glyph.base)
        {
            rule.paint(bounds, glyph.style.flags & BOLD != 0, ink, window);
            return;
        }
        let mut buf = [0; 4];
        let other;
        let layout: &LineLayout = if glyph.base.is_ascii_graphic() && glyph.marks.is_empty() {
            let face = usize::from((glyph.style.flags & (BOLD | ITALIC)) >> 1);
            self.ascii[face][glyph.base as usize - b'!' as usize].get_or_insert_with(|| {
                shape(glyph.base.encode_utf8(&mut buf), glyph.style.flags, window)
            })
        } else {
            let text = if glyph.marks.is_empty() {
                glyph.base.encode_utf8(&mut buf) as &str
            } else {
                self.cluster.clear();
                self.cluster.push(glyph.base);
                self.cluster.extend(glyph.marks.chars().map(safe));
                &self.cluster
            };
            other = shape(text, glyph.style.flags, window);
            other.as_ref()
        };

        // A fallback font can be proportional or use an advance larger than the
        // wire cell. Fit the cluster as a unit; never move the following column.
        let fit = if layout.width > bounds.size.width {
            bounds.size.width / layout.width
        } else {
            1.
        };
        let left = bounds.origin.x + (bounds.size.width - layout.width * fit) / 2.;
        let baseline = bounds.origin.y + baseline;
        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            for run in &layout.runs {
                for g in &run.glyphs {
                    let at = point(left + g.position.x * fit, baseline - g.position.y * fit);
                    if g.is_emoji {
                        let _ = window.paint_emoji(at, run.font_id, g.id, MONO * fit);
                    } else {
                        let _ = window.paint_glyph(at, run.font_id, g.id, MONO * fit, ink);
                    }
                }
            }
        });
    }
}

// Dots and dashes are anchored to the pane (not each style run), including
// partial strokes where the underline color changes or a run ends.
fn strokes(
    x: Pixels,
    width: Pixels,
    on: Pixels,
    off: Pixels,
    mut draw: impl FnMut(Pixels, Pixels),
) {
    let period = on + off;
    let mut left = x - x % period;
    let end = x + width;
    while left < end {
        let start = left.max(x);
        let stop = (left + on).min(end);
        if start < stop {
            draw(start, stop - start);
        }
        left += period;
    }
}

fn paint_background(window: &mut Window, bounds: Bounds<Pixels>, style: Style) {
    // An explicitly selected RGB identical to BACKGROUND still occludes a
    // deep negative-z image. Only the default background is transparent here.
    if style.bg.is_some() || style.flags & style::INVERSE != 0 {
        window.paint_quad(fill(bounds, rgb(colors(style).bg)));
    }
}

fn paint_style(
    window: &mut Window,
    origin: Point<Pixels>,
    x: Pixels,
    width: Pixels,
    m: Metrics,
    style: Style,
) {
    let left = origin.x + x;
    if style.flags & HIDDEN != 0 {
        return;
    }
    let ink = colors(style);
    let line = |x, y, width| Bounds::new(point(x, y), size(width, px(1.)));
    let bottom = origin.y + m.cell.height;
    let y = (origin.y + m.baseline + px(1.)).min(bottom - px(2.));
    let color = rgb(ink.underline);
    match style::underline(style.flags) {
        Some(Underline::Curl) => window.paint_underline(
            point(left, y.min(bottom - px(3.))),
            width,
            &UnderlineStyle {
                color: Some(color.into()),
                thickness: px(1.),
                wavy: true,
            },
        ),
        Some(Underline::Double) => {
            window.paint_quad(fill(line(left, y - px(1.), width), color));
            window.paint_quad(fill(line(left, y + px(1.), width), color));
        }
        Some(pattern @ (Underline::Dotted | Underline::Dashed)) => {
            let (on, off) = if pattern == Underline::Dotted {
                (1., 2.)
            } else {
                (4., 3.)
            };
            strokes(x, width, px(on), px(off), |offset, w| {
                window.paint_quad(fill(line(origin.x + offset, y, w), color));
            });
        }
        Some(Underline::Single) => window.paint_quad(fill(line(left, y, width), color)),
        None => {}
    }
    if style.flags & STRIKE != 0 {
        window.paint_quad(fill(
            line(left, origin.y + m.baseline - MONO * 0.3, width),
            rgb(ink.fg),
        ));
    }
}

fn style_at(row: &Row, col: u16) -> Style {
    row.styles
        .get(row.styles.partition_point(|run| run.end <= col))
        .filter(|run| run.start <= col)
        .map_or_else(Style::default, |run| run.style)
}

fn cursor_span(row: &Row, col: u16, cols: u16) -> (u16, u16) {
    let mut head = col;
    if style_at(row, col).flags & SPACER != 0 && col > 0 && style_at(row, col - 1).flags & WIDE != 0
    {
        head -= 1;
    }
    let wide = style_at(row, head).flags & WIDE != 0 && cols - head >= 2;
    (head, if wide { 2 } else { 1 })
}

pub(super) fn paint(
    grid: &Grid,
    top: u64,
    bounds: Bounds<Pixels>,
    focused: bool,
    window: &mut Window,
    cx: &mut App,
) {
    let m = metrics(window);
    let cols = grid
        .cols
        .min((bounds.size.width / m.cell.width).ceil() as u16);
    let rows = grid
        .rows
        .min((bounds.size.height / m.cell.height).ceil() as u16);
    let live = grid.history_end();
    let top = top.clamp(grid.history_start, live);
    let mut glyph_cache = GlyphCache::new();
    window.with_content_mask(Some(ContentMask { bounds }), |window| {
        window.paint_quad(fill(bounds, rgb(BACKGROUND)));
        let picture_view = ImageViewport {
            origin: bounds.origin,
            cell: m.cell,
            history_offset: live - top,
            clip: Bounds::new(
                bounds.origin,
                size(
                    m.cell.width * f32::from(cols),
                    m.cell.height * f32::from(rows),
                ),
            )
            .intersect(&window.content_mask().bounds),
        };
        let images = Pictures::new(grid, picture_view, window, cx);
        let (below_bg, below_text, over_text) = layers(&grid.placements);
        images.paint(below_bg, window, cx);
        let visible = grid
            .history
            .range((top - grid.history_start) as usize..)
            .chain(&grid.screen)
            .take(usize::from(rows))
            .enumerate()
            .map(|(y, row)| {
                let origin = bounds.origin + point(px(0.), m.cell.height * y as f32);
                (y as u16, origin, row)
            });
        let span = |origin: Point<Pixels>, col: u16, width: u16| {
            Bounds::new(
                origin + point(m.cell.width * f32::from(col), px(0.)),
                size(m.cell.width * f32::from(width), m.cell.height),
            )
        };
        if !below_text.is_empty() {
            for (_, origin, row) in visible.clone() {
                for run in row.styles.iter().take_while(|r| r.start < cols) {
                    let bg = span(origin, run.start, run.end.min(cols) - run.start);
                    paint_background(window, bg, run.style);
                }
            }
            images.paint(below_text, window, cx);
        }
        for (y, origin, row) in visible {
            let cell_bounds = |col, width| span(origin, col, width);
            // Style spans extend independently of the sparse base text: an
            // erased line with a background or underline can have zero glyphs.
            for run in row.styles.iter().take_while(|r| r.start < cols) {
                if below_text.is_empty() {
                    let bg = cell_bounds(run.start, run.end.min(cols) - run.start);
                    paint_background(window, bg, run.style);
                }
                paint_style(
                    window,
                    origin,
                    m.cell.width * f32::from(run.start),
                    m.cell.width * f32::from(run.end.min(cols) - run.start),
                    m,
                    run.style,
                );
            }
            let (cx, cy) = grid.cursor;
            let cursor = (grid.cursor_visible && top == live && cy == y && cx < cols)
                .then(|| cursor_span(row, cx, cols));
            if let Some((head, width)) = cursor.filter(|_| focused) {
                window.paint_quad(fill(cell_bounds(head, width), rgb(CURSOR)));
            }
            glyphs(row, cols, |g| {
                let cell = cell_bounds(g.col, g.width);
                let color = if focused && cursor.is_some_and(|(head, _)| head == g.col) {
                    BACKGROUND
                } else {
                    colors(g.style).fg
                };
                glyph_cache.draw(g, cell, m.baseline, rgb(color).into(), window);
            });
            if let Some((head, width)) = cursor.filter(|_| !focused) {
                window.paint_quad(outline(
                    cell_bounds(head, width),
                    rgb(CURSOR),
                    BorderStyle::Solid,
                ));
            }
        }
        images.paint(over_text, window, cx);
    });
}

#[cfg(test)]
mod tests;
