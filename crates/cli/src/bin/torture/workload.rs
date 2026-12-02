use std::fmt::Write as _;

use anyhow::{Result, ensure};
use astynomux_core::{Color, Flags, NamedColor, Size, Terminal};

// SplitMix64: fixed-width arithmetic, including for seed 0. No shared RNG
// between scheduling, input, or parser cases: OS read boundaries aren't seeds.
pub(super) struct Rng(pub u64);

impl Rng {
    pub fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e3779b97f4a7c15);
        let z = (self.0 ^ (self.0 >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
        let z = (z ^ (z >> 27)).wrapping_mul(0x94d049bb133111eb);
        z ^ (z >> 31)
    }

    pub fn below(&mut self, limit: u16) -> u16 {
        (self.next() % u64::from(limit)) as u16
    }
}

pub(super) fn paste_text(seed: u64, on: bool) -> String {
    let mut rng = Rng(seed ^ if on { 113 } else { 227 });
    // ASCII also survives the UTF-16 console boundary on Windows. No '!' --
    // that byte delimits packets independently of their (possibly wrong) size.
    (0..256)
        .map(|_| char::from(b'A' + rng.below(26) as u8))
        .collect()
}

pub(super) fn point(seed: u64) -> (u16, u16) {
    let mut rng = Rng(seed);
    (rng.below(40), rng.below(12))
}

pub(super) const BURSTS: usize = 8;
pub(super) const QUARTERS: usize = 4;
pub(super) const REPEATS: usize = 2500;

pub(super) fn witness(seed: u64, burst: usize, quarter: usize) -> String {
    let mut rng = Rng(seed ^ (burst * QUARTERS + quarter) as u64);
    format!("w{burst}-{quarter}-{:016x}", rng.next())
}

pub(super) fn parser(seed: u64) -> Result<()> {
    const W: u16 = 31;
    const H: u16 = 7;
    let mut term = Terminal::new(Size::new(W, H)?);
    let mut rng = Rng(seed);
    let mut split = Rng(seed ^ 0x903e);
    let mut expected = [(' ', false); W as usize * H as usize];
    let mut cursor = (0, 0);
    let (mut chunks, mut bytes) = (0, 0);
    let mut stream = String::new();
    for batch in 0..16 {
        stream.clear();
        for _ in 0..48 {
            // Leave a spare column: this oracle models addressed writes, not
            // soft wrapping, and every chosen scalar occupies exactly one cell.
            let (x, y) = (rng.below(W - 1), rng.below(H));
            let ch = ['é', 'λ', 'j', 'Ж', '7'][rng.below(5) as usize];
            let bold = rng.below(2) != 0;
            let sgr = if bold { "1;31" } else { "0" };
            write!(stream, "\x1b[{};{}H\x1b[{sgr}m{ch}", y + 1, x + 1)?;
            expected[(y * W + x) as usize] = (ch, bold);
            cursor = (x + 1, y);
        }
        let frame = format!("\x1b_Gi={batch};abcd\x1b\\");
        stream.push_str(&frame);
        let mut left = stream.as_bytes();
        bytes += left.len();
        while !left.is_empty() {
            let n = (1 + split.below(17) as usize).min(left.len());
            term.feed(&left[..n]);
            left = &left[n..];
            chunks += 1;
        }
        ensure!(
            term.cursor() == cursor,
            "parser batch {batch}: cursor {:?} != {cursor:?}",
            term.cursor()
        );
        let records = term.take_graphics();
        ensure!(
            records.len() == 1 && records[0] == frame.as_bytes(),
            "parser batch {batch}: wrong APC framing: {records:?}"
        );
        for y in 0..H {
            for x in 0..W {
                let (ch, bold) = expected[(y * W + x) as usize];
                let c = term.cell(x, y).unwrap();
                let fg = Color::Named(if bold {
                    NamedColor::Red
                } else {
                    NamedColor::Foreground
                });
                ensure!(
                    c.c == ch && c.flags.contains(Flags::BOLD) == bold && c.fg == fg,
                    "parser batch {batch} ({x},{y}): wanted {ch:?} bold={bold} fg={fg:?}, got {c:?}"
                );
            }
        }
    }
    println!(
        "chunked parser: {bytes} bytes / {chunks} seeded fragments; 16 grids and graphics records verified"
    );
    Ok(())
}
