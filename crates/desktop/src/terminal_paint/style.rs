use astynomux_client::{Paint, Style};

use crate::chrome::{ANSI, Chrome, TERMINAL_CURSOR as CURSOR, TERMINAL_INK as FOREGROUND};

pub(super) const BACKGROUND: u32 = Chrome::DARK.surface;

pub(super) const INVERSE: u16 = 1;
pub(super) const BOLD: u16 = 2;
pub(super) const ITALIC: u16 = 4;
pub(super) const WIDE: u16 = 32;
pub(super) const SPACER: u16 = 64;
const DIM: u16 = 128;
pub(super) const HIDDEN: u16 = 256;
pub(super) const STRIKE: u16 = 512;
pub(super) const MARGIN: u16 = 1024;

fn dim(rgb: u32) -> u32 {
    let channel = |shift: u32| (((rgb >> shift) & 255) * 2 / 3) << shift;
    channel(16) | channel(8) | channel(0)
}

fn resolve(paint: Option<Paint>, default: u32) -> u32 {
    match paint {
        Some(Paint::Rgb([r, g, b])) => u32::from_be_bytes([0, r, g, b]),
        Some(Paint::Indexed(i @ 0..=15)) => ANSI[usize::from(i)],
        Some(Paint::Indexed(i @ 16..=231)) => {
            let levels = [0, 95, 135, 175, 215, 255];
            let n = usize::from(i - 16);
            u32::from_be_bytes([0, levels[n / 36], levels[n / 6 % 6], levels[n % 6]])
        }
        Some(Paint::Indexed(i)) => {
            let gray = 8 + (i - 232) * 10;
            u32::from_be_bytes([0, gray, gray, gray])
        }
        Some(Paint::Named(n @ 0..=15)) => ANSI[usize::from(n)],
        Some(Paint::Named(256)) => FOREGROUND,
        Some(Paint::Named(257)) => BACKGROUND,
        Some(Paint::Named(258)) => CURSOR,
        Some(Paint::Named(n @ 259..=266)) => dim(ANSI[usize::from(n - 259)]),
        Some(Paint::Named(267)) => ANSI[15],
        Some(Paint::Named(268)) => dim(FOREGROUND),
        _ => default,
    }
}

pub(super) struct Colors {
    pub fg: u32,
    pub bg: u32,
    pub underline: u32,
}

pub(super) fn colors(style: Style) -> Colors {
    let mut fg = resolve(style.fg, FOREGROUND);
    let mut bg = resolve(style.bg, BACKGROUND);
    if style.flags & DIM != 0 {
        fg = dim(fg);
    }
    if style.flags & INVERSE != 0 {
        std::mem::swap(&mut fg, &mut bg);
    }
    Colors {
        fg,
        bg,
        underline: resolve(style.underline, fg),
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Underline {
    Single,
    Double,
    Curl,
    Dotted,
    Dashed,
}

pub(super) fn underline(flags: u16) -> Option<Underline> {
    if flags & 2048 != 0 {
        Some(Underline::Double)
    } else if flags & 4096 != 0 {
        Some(Underline::Curl)
    } else if flags & 8192 != 0 {
        Some(Underline::Dotted)
    } else if flags & 16384 != 0 {
        Some(Underline::Dashed)
    } else if flags & 8 != 0 {
        Some(Underline::Single)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xterm_cube_and_grayscale_have_distinct_endpoints() {
        for (index, rgb) in [
            (16, 0),
            (67, 0x5f87af),
            (231, 0xffffff),
            (232, 0x080808),
            (255, 0xeeeeee),
        ] {
            assert_eq!(resolve(Some(Paint::Indexed(index)), FOREGROUND), rgb);
        }
    }

    #[test]
    fn inverse_dim_keeps_explicit_underline_and_swaps_roles() {
        let ink = colors(Style {
            flags: INVERSE | DIM,
            fg: Some(Paint::Rgb([60, 120, 180])),
            bg: Some(Paint::Named(267)),
            underline: Some(Paint::Named(258)),
        });
        assert_eq!(
            (ink.fg, ink.bg, ink.underline),
            (ANSI[15], 0x285078, CURSOR)
        );
        let ink = colors(Style {
            flags: INVERSE,
            ..Style::default()
        });
        assert_eq!((ink.bg, ink.underline), (FOREGROUND, BACKGROUND));
    }
}
