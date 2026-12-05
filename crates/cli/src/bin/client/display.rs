use std::io::{self, BufWriter, Write};

use astynomux_core::protocol::Frame;
use tokio::sync::{mpsc, watch};

use super::tty;

// Stay on the primary screen: the terminal emulator's own scrollback is our
// history viewer. A whole-screen repaint must *not* push the previous screen
// into that history. Only rows explicitly sent as history get scrolled out.
fn paint(
    frame: &Frame,
    (width, host_rows): (u16, u16),
    stop: &watch::Receiver<bool>,
    out: &mut impl Write,
) -> io::Result<()> {
    let cols = width.min(frame.cols);
    // Disable autowrap while drawing, including when a differently-sized peer
    // has most recently resized the pane. Position each physical row explicitly.
    out.write_all(b"\x1b[?25l\x1b[?7l\x1b[0m")?;
    for row in &frame.history {
        if *stop.borrow() {
            return Ok(());
        }
        out.write_all(b"\x1b[H\x1b[2K")?;
        row.write_ansi(out, cols)?;
        write!(out, "\x1b[{host_rows};1H\n")?;
    }
    out.write_all(b"\x1b[H\x1b[J")?;
    for (y, row) in frame.screen.iter().take(usize::from(host_rows)).enumerate() {
        if *stop.borrow() {
            return Ok(());
        }
        write!(out, "\x1b[{};1H", y + 1)?;
        row.write_ansi(out, cols)?;
    }
    let (x, y) = frame.cursor;
    write!(out, "\x1b[{};{}H", u32::from(y) + 1, u32::from(x) + 1)?;
    out.write_all(if frame.bracketed_paste {
        b"\x1b[?2004h"
    } else {
        b"\x1b[?2004l"
    })?;
    out.write_all(if frame.application_cursor {
        b"\x1b[?1h"
    } else {
        b"\x1b[?1l"
    })?;
    out.write_all(b"\x1b[?7h")?;
    if frame.cursor_visible {
        out.write_all(b"\x1b[?25h")?;
    }
    out.flush()
}

pub(super) fn run(
    mut frames: mpsc::Receiver<Frame>,
    stop: watch::Receiver<bool>,
) -> io::Result<()> {
    let mut output = BufWriter::new(io::stdout().lock());
    let mut drew = false;
    let result = (|| {
        while let Some(frame) = frames.blocking_recv() {
            if *stop.borrow() {
                continue;
            }
            drew = true;
            let size = tty::size().unwrap_or((frame.cols, frame.rows));
            paint(&frame, size, &stop, &mut output)?;
        }
        Ok(())
    })();
    if drew {
        output.write_all(b"\x1b[0m\x1b[?7h\x1b[?2004l\x1b[?1l\x1b[?25h\r\n")?;
        output.flush()?;
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use astynomux_core::{Size, TermMode, Terminal};

    #[test]
    fn a_narrower_view_clips_at_its_margin_without_overwriting_the_last_cell() {
        let mut pane = Terminal::new(Size::new(12, 3).unwrap());
        pane.feed("abcdefghij\r\n12345界".as_bytes());
        let mut host = Terminal::new(Size::new(6, 3).unwrap());
        let mut rendered = Vec::new();
        let (_, stop) = watch::channel(false);
        paint(
            &Frame::capture(&pane, 1, 2, 1, None),
            (6, 3),
            &stop,
            &mut rendered,
        )
        .unwrap();
        host.feed(&rendered);
        assert_eq!(host.row_text(0).as_deref(), Some("abcdef"));
        assert_eq!(host.row_text(1).as_deref(), Some("12345"));
    }

    #[test]
    fn repaint_preserves_history_styles_wide_cells_and_keyboard_modes() {
        let size = Size::new(8, 3).unwrap();
        let mut pane = Terminal::with_scrollback(size);
        let mut host = Terminal::with_scrollback(size);
        let (_, stop) = watch::channel(false);
        let mut end = None;
        for (revision, bytes) in [
            "\x1b[1;31m界e\u{301}\x1b[0m\r\nsecond\r\nthird\r\nfourth",
            "\r\nfifth\x1b[?2004h\x1b[?1h\x1b[?25l",
            "\x1b[2;1H\x1b[Kx\x1b[?2004l\x1b[?1l\x1b[?25h",
        ]
        .into_iter()
        .enumerate()
        {
            pane.feed(bytes.as_bytes());
            let frame = Frame::capture(&pane, 1, 2, revision as u64, end);
            end = Some(frame.history_from + frame.history.len() as u64);
            let mut rendered = Vec::new();
            paint(&frame, (size.cols(), size.rows()), &stop, &mut rendered).unwrap();
            host.feed(&rendered);
            assert_eq!(host.history_len(), pane.history_len());
            for y in 0..host.history_len() {
                for x in 0..size.cols() {
                    assert_eq!(host.history_cell(x, y), pane.history_cell(x, y));
                }
            }
            for y in 0..size.rows() {
                assert_eq!(host.row_text(y), pane.row_text(y));
            }
            assert_eq!(host.cursor(), pane.cursor());
            let modes = TermMode::APP_CURSOR | TermMode::BRACKETED_PASTE | TermMode::SHOW_CURSOR;
            assert_eq!(host.modes() & modes, pane.modes() & modes);
        }
    }
}
