use std::io::{self, BufRead, IsTerminal, Write};
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use astynomux_core::{
    Axis, Color, CommandBuilder, Direction, ExitStatus, Flags, NamedColor, Pane, Sessions, Size,
    Terminal,
};
use terminal_size::{Height, Width, terminal_size_of};

/// Each role is a real interactive child. Both read dimensions from the slave.
pub(super) fn child(tag: char) -> Result<ExitStatus> {
    ensure!(
        io::stdin().is_terminal() && io::stdout().is_terminal(),
        "session child needs a PTY"
    );
    #[cfg(windows)]
    astynomux_cli::enable_vt_output()?;
    let mut out = io::BufWriter::new(io::stdout().lock());
    let title = match tag {
        'L' => "\x1b[1;31mleft-raspberry",
        'R' => "\x1b[4;32mright-blueberry!",
        _ => unreachable!(),
    };
    write!(out, "\x1b[H{title}\x1b[0m")?;
    out.flush()?;
    for line in io::stdin().lock().lines() {
        match line?.as_str() {
            "size" => {
                let (Width(w), Height(h)) =
                    terminal_size_of(io::stdout()).context("read slave dimensions")?;
                write!(out, "\x1b[4;1H\x1b[2K{tag} {w}x{h}")?;
            }
            request @ ("log" | "flood") => {
                // Start at the top; use natural full-screen scrolling, not
                // cursor addressing, to push numbered rows into history.
                write!(out, "\x1b[2J\x1b[H{tag}00")?;
                let last = if request == "log" { 9 } else { 10_008 };
                for n in 1..=last {
                    write!(out, "\r\n{tag}{n:02}")?;
                }
            }
            "next" => write!(out, "\r\n{tag}10\r\n{tag}11\r\n{tag}12")?,
            "finish" => {
                write!(out, "\x1b[5;1H\x1b[2K{tag} headless")?;
                out.flush()?;
                return Ok(ExitStatus::with_exit_code(17));
            }
            other => bail!("unknown child input {other:?}"),
        }
        out.flush()?;
    }
    Ok(ExitStatus::with_exit_code(0))
}

fn command(arg: &str) -> Result<CommandBuilder> {
    let mut cmd = CommandBuilder::new(std::env::current_exe()?);
    cmd.arg(arg);
    Ok(cmd)
}

// Each checkpoint drops its revision receiver on return.
async fn await_row(pane: &Pane, row: u16, text: &str) -> Result<()> {
    let mut changed = pane.subscribe();
    let read = || pane.with_terminal(|t| t.row_text(row));
    tokio::time::timeout(Duration::from_secs(5), async {
        while read().as_deref() != Some(text) {
            changed.changed().await?;
        }
        Ok(())
    })
    .await
    .with_context(|| {
        format!(
            "timed out waiting for row {row} = {text:?}; saw {:?}",
            read()
        )
    })?
}

fn title_grid(t: &Terminal, size: Size, text: &str, color: NamedColor, flag: Flags) -> Result<()> {
    super::dump(t)?;
    ensure!(t.size() == size, "grid size mismatch");
    let width = size.cols() as usize;
    for (row, chunk) in text.as_bytes().chunks(width).enumerate() {
        ensure!(
            t.row_text(row as u16).as_deref() == Some(std::str::from_utf8(chunk)?),
            "incorrect title row {row}"
        );
        for col in 0..chunk.len() {
            let cell = t.cell(col as u16, row as u16).unwrap();
            ensure!(
                cell.fg == Color::Named(color) && cell.flags.contains(flag),
                "wrong style at ({col},{row})"
            );
        }
    }
    let cursor = ((text.len() % width) as u16, (text.len() / width) as u16);
    ensure!(t.cursor() == cursor, "expected title cursor {cursor:?}");
    Ok(())
}

async fn probe_size(pane: &Pane, tag: char, size: Size) -> Result<()> {
    pane.write(b"size\r").await?;
    let expected = format!("{tag} {}x{}", size.cols(), size.rows());
    await_row(pane, 3, &expected).await?;
    println!(
        "slave size report: {}",
        pane.with_terminal(|t| t.row_text(3).unwrap())
    );
    Ok(())
}

fn view(t: &Terminal) -> Vec<String> {
    (0..t.size().rows())
        .map(|y| t.view_row_text(y).unwrap())
        .collect()
}

async fn scroll_demo(pane: &Pane, tag: char) -> Result<()> {
    pane.write(b"log\r").await?;
    await_row(pane, 4, &format!("{tag}09")).await?;
    pane.with_terminal(|t| -> Result<()> {
        let count = t.history_len();
        println!("{tag} history ({count} rows, oldest first):");
        ensure!(count >= 5, "missing {tag} history");
        for i in 0..count {
            let row = t.history_row_text(i).context("missing history row")?;
            println!("  {i}: {row:?}");
            if i >= count - 5 {
                ensure!(
                    row == format!("{tag}{:02}", i - (count - 5)),
                    "wrong history row {i}"
                );
            }
        }
        println!("{tag} live:");
        super::dump(t)?;
        for y in 0..5 {
            ensure!(
                t.row_text(y) == Some(format!("{tag}{:02}", 5 + y)),
                "wrong live row {y}"
            );
        }
        Ok(())
    })?;
    pane.scroll_up(3);
    let (offset, anchor) = pane.with_terminal(|t| (t.scroll_offset(), view(t)));
    ensure!(
        offset == 3 && anchor.first() == Some(&format!("{tag}02")),
        "incorrect scrolled view: {anchor:?}"
    );
    pane.write(b"next\r").await?;
    await_row(pane, 4, &format!("{tag}12")).await?;
    pane.with_terminal(|t| -> Result<()> {
        let now = view(t);
        println!(
            "{tag} anchored: {now:?}, offset {offset} -> {}, live bottom {:?}",
            t.scroll_offset(),
            t.row_text(4).unwrap()
        );
        ensure!(
            anchor == now && t.scroll_offset() > offset,
            "new output moved the view"
        );
        Ok(())
    })?;
    pane.scroll_down(usize::MAX);
    pane.with_terminal(|t| -> Result<()> {
        ensure!(
            t.scroll_offset() == 0 && (0..5).all(|y| t.view_row_text(y) == t.row_text(y)),
            "did not return to live"
        );
        println!("{tag} back at live: {:?}", view(t));
        Ok(())
    })
}

async fn observe() -> Result<()> {
    let mut sessions = Sessions::default();
    let id = sessions
        .create(command("--session-child-left")?, Size::new(40, 5)?)
        .await?;
    ensure!(sessions.list().eq([id]), "wrong session list after create");
    let session = sessions.get_mut(id).context("missing created session")?;
    let left = session.focused();
    let right = session
        .split(left, Axis::Horizontal, command("--session-child-right")?)
        .await?;
    println!("session {id:?} split: {:?}", session.rectangles());
    let panes = [
        (left, 'L', "left-raspberry", NamedColor::Red, Flags::BOLD),
        (
            right,
            'R',
            "right-blueberry!",
            NamedColor::Green,
            Flags::UNDERLINE,
        ),
    ];
    let initial = Size::new(20, 5)?;
    for (id, tag, text, color, flag) in panes {
        let pane = session.pane(id).context("missing split pane")?;
        await_row(pane, 0, text).await?;
        println!("{tag} {id:?} before resize:");
        pane.with_terminal(|t| title_grid(t, initial, text, color, flag))?;
    }
    session.move_focus(Direction::Right);
    for (direction, expected) in [(Direction::Left, left), (Direction::Right, right)] {
        let focused = session.move_focus(direction);
        println!("focus {direction:?}: {focused:?}");
        ensure!(
            focused == expected && session.focused() == expected,
            "incorrect focus"
        );
    }
    let total = Size::new(21, 5)?;
    session.resize(total)?;
    println!("resized rectangles: {:?}", session.rectangles());
    for (id, tag, text, color, flag) in panes {
        let pane = session.pane(id).context("missing resized pane")?;
        let size = Size::new(if id == left { 10 } else { 11 }, 5)?;
        println!("{tag} {id:?} reflowed:");
        pane.with_terminal(|t| title_grid(t, size, text, color, flag))?;
        probe_size(pane, tag, size).await?;
        scroll_demo(pane, tag).await?;
    }
    // No observer or render loop between releasing the child and its EOF.
    let pane = session.pane(right).unwrap();
    pane.write(b"finish\r").await?;
    let status = pane.wait().await?;
    let trailer = pane.with_terminal(|t| t.row_text(4));
    ensure!(
        status.exit_code() == 17 && trailer.as_deref() == Some("R headless"),
        "lost unattended output"
    );
    println!(
        "without a view: exit {}, final row {trailer:?}",
        status.exit_code()
    );
    sessions.close_pane(id, right).await?;
    let session = sessions.get(id).context("close removed the survivor")?;
    ensure!(
        session.pane(right).is_none() && session.focused() == left,
        "closed pane still accessible/focused"
    );
    let [(only, rect)] = session.rectangles() else {
        bail!("did not collapse the split")
    };
    println!("after closing {right:?}: {only:?} at {rect:?}");
    ensure!(
        *only == left && rect.x == 0 && rect.y == 0 && rect.size == total,
        "survivor not promoted"
    );
    let survivor = session.pane(left).context("missing promoted pane")?;
    probe_size(survivor, 'L', total).await?;
    survivor.write(b"flood\r").await?;
    await_row(survivor, 4, "L10008").await?;
    survivor.with_terminal(|t| -> Result<()> {
        let count = t.history_len();
        let oldest = t.history_row_text(0);
        let newest = t.history_row_text(count.saturating_sub(1));
        println!("after flood: {count} history rows, oldest {oldest:?}, newest {newest:?}");
        ensure!(
            count == 10_000
                && oldest.as_deref() == Some("L04")
                && newest.as_deref() == Some("L10003"),
            "history did not evict exactly the oldest rows"
        );
        Ok(())
    })?;
    sessions.kill(id).await?;
    let remaining: Vec<_> = sessions.list().collect();
    println!("sessions after kill: {remaining:?}");
    ensure!(remaining.is_empty(), "session still listed");
    Ok(())
}

pub(super) async fn run() -> Result<ExitStatus> {
    tokio::time::timeout(Duration::from_secs(20), observe())
        .await
        .context("session demo timed out")??;
    Ok(ExitStatus::with_exit_code(0))
}
