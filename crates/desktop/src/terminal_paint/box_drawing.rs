//! Light box-drawing rules meet at the cell edge, not at the font's ascent or
//! advance. These are ordinary VT cells (including inside tool-call cards),
//! not patterns recognized in shell output. Other glyphs use font fallback.
use gpui::{Bounds, Hsla, PathBuilder, Pixels, Window, fill, point, px, size};

use crate::chrome::HAIR;

const L: u8 = 1;
const R: u8 = 2;
const U: u8 = 4;
const D: u8 = 8;
const ARC: u8 = 16;

pub(super) struct Rule(u8);

impl Rule {
    pub(super) fn for_char(c: char) -> Option<Self> {
        Some(Self(match c {
            '─' => L | R,
            '│' => U | D,
            '┌' => R | D,
            '┐' => L | D,
            '└' => R | U,
            '┘' => L | U,
            '├' => R | U | D,
            '┤' => L | U | D,
            '┬' => L | R | D,
            '┴' => L | R | U,
            '┼' => L | R | U | D,
            '╭' => ARC | R | D,
            '╮' => ARC | L | D,
            '╰' => ARC | R | U,
            '╯' => ARC | L | U,
            '╴' => L,
            '╵' => U,
            '╶' => R,
            '╷' => D,
            _ => return None,
        }))
    }

    // Snap the stroke, not the cell. Adjacent cells must share the PTY's exact
    // boundary even on fractional display scales.
    pub(super) fn strokes(
        &self,
        b: Bounds<Pixels>,
        width: Pixels,
        scale: f32,
    ) -> [Option<Bounds<Pixels>>; 2] {
        let snap = |n: Pixels| (n * scale).round() / scale;
        let x = snap(b.center().x - width / 2.);
        let y = snap(b.center().y - width / 2.);
        let left = if self.0 & L != 0 { b.left() } else { x };
        let right = if self.0 & R != 0 {
            b.right()
        } else {
            x + width
        };
        let top = if self.0 & U != 0 { b.top() } else { y };
        let bottom = if self.0 & D != 0 {
            b.bottom()
        } else {
            y + width
        };
        [
            (self.0 & (L | R) != 0).then(|| Bounds::new(point(left, y), size(right - left, width))),
            (self.0 & (U | D) != 0).then(|| Bounds::new(point(x, top), size(width, bottom - top))),
        ]
    }

    pub(super) fn paint(&self, cell: Bounds<Pixels>, bold: bool, ink: Hsla, window: &mut Window) {
        let width = if bold { HAIR * 2. } else { HAIR };
        let strokes = self.strokes(cell, width, window.scale_factor());
        if self.0 & ARC != 0
            && let [Some(h), Some(v)] = strokes
        {
            let corner = point(v.center().x, h.center().y);
            let x = if self.0 & L != 0 { h.left() } else { h.right() };
            let y = if self.0 & U != 0 { v.top() } else { v.bottom() };
            let radius = (x - corner.x).abs().min((y - corner.y).abs());
            let dx = if x < corner.x { -radius } else { radius };
            let dy = if y < corner.y { -radius } else { radius };
            let mut path = PathBuilder::stroke(width);
            path.move_to(point(x, corner.y));
            path.line_to(corner + point(dx, px(0.)));
            path.curve_to(corner + point(px(0.), dy), corner);
            path.line_to(point(corner.x, y));
            if let Ok(path) = path.build() {
                window.paint_path(path, ink);
            }
        } else {
            for stroke in strokes.into_iter().flatten() {
                window.paint_quad(fill(stroke, ink));
            }
        }
    }
}
