//! Run inside a terminal pane, not in the daemon. No model, network, or GPU API.
use std::ffi::OsString;
use std::fs::File;
use std::io::{self, IsTerminal, Read, Write};

use anyhow::{Result, bail, ensure};
use astynomux_cli::console::{Console, read_keyboard};
use base64::{display::Base64Display, engine::general_purpose::STANDARD};

// 70-byte, 1x1 RGBA PNG. The single source pixel is (255, 0, 0, 255).
const RED: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGP4z8DwHwAFAAH/iZk9HQAAAABJRU5ErkJggg==";
const EARTH: &[u8] = include_bytes!("../../../docs/kitty-earth.png");

fn draw(out: &mut impl Write, mut png: impl Read) -> io::Result<()> {
    write!(
        out,
        "\x1b[2J\x1b[3J\x1b[HINLINE RASTERS\x1b[3;4H\x1b_Ga=T,f=100,i=1,C=1,q=2;{RED}\x1b\\"
    )?;
    out.write_all(b"\x1b[3;7H\x1b_Ga=p,i=1,c=2,r=1,C=1,q=2\x1b\\\x1b[3;11H1 px / enlarged")?;
    out.write_all(b"\x1b[5;4HPNG at (3,6) / 24 x 12 cells\x1b[7;4H")?;
    let mut chunk = Vec::with_capacity(3072);
    let mut header = "a=T,f=100,i=2,c=24,r=12,C=1,q=2,";
    loop {
        chunk.clear();
        let count = (&mut png).take(3072).read_to_end(&mut chunk)?;
        let more = u8::from(count == 3072);
        write!(
            out,
            "\x1b_G{header}m={more};{}\x1b\\",
            Base64Display::new(&chunk, &STANDARD)
        )?;
        if more == 0 {
            break;
        }
        header = "";
    }
    out.write_all(b"\x1b[20;4Hs: scroll 3 rows   c: clear\x1b[21;4Hr: redraw          q: quit")?;
    out.flush()
}

fn images(file: Option<OsString>) -> Result<()> {
    let mut out = io::stdout().lock();
    let redraw = |out: &mut io::StdoutLock<'_>| match &file {
        Some(path) => draw(out, File::open(path)?),
        None => draw(out, EARTH),
    };
    redraw(&mut out)?;
    read_keyboard(|input| {
        match input {
            b"q" => return Ok(false),
            b"r" => redraw(&mut out)?,
            b"s" => out.write_all(b"\x1b[999;1H\r\n\r\n\r\nScrolled three rows.")?,
            b"c" => out.write_all(b"\x1b[2J\x1b[HScreen cleared.  r: redraw   q: quit")?,
            _ => (),
        }
        out.flush()?;
        Ok(true)
    })?;
    Ok(())
}

fn keyboard() -> Result<()> {
    let mut out = io::stdout().lock();
    out.write_all(b"\x1b[2J\x1b[3J\x1b[HPTY KEY BYTES\r\nCtrl+G, then Ctrl+Shift+G.\r\np: plain   k: Kitty   q: quit\r\n\r\nKitty flags 3; querying terminal.\r\n\x1b[>3u\x1b[?u")?;
    out.flush()?;
    let mut enhanced = true;
    let input = read_keyboard(|bytes| {
        match bytes {
            b"q" => return Ok(false),
            b"p" if enhanced => {
                out.write_all(b"Plain; querying terminal.\r\n\x1b[<u\x1b[?u")?;
                enhanced = false;
            }
            b"k" if !enhanced => {
                out.write_all(b"Kitty; querying terminal.\r\n\x1b[>3u\x1b[?u")?;
                enhanced = true;
            }
            _ => {
                // Display bytes actually read, not predictions based on a key name.
                for &b in bytes {
                    if b == 0x1b {
                        out.write_all(b" ESC")?;
                    } else if b.is_ascii_graphic() {
                        out.write_all(&[b])?;
                    } else {
                        write!(out, " <{b:02x}>")?;
                    }
                }
                out.write_all(b"\r\n")?;
            }
        }
        out.flush()?;
        Ok(true)
    });
    if enhanced {
        out.write_all(b"\x1b[<u")?;
    }
    out.flush()?;
    Ok(input?)
}

fn main() -> Result<()> {
    let mut args = std::env::args_os().skip(1);
    let mode = args.next();
    ensure!(
        io::stdin().is_terminal() && io::stdout().is_terminal(),
        "run this probe inside a pane"
    );
    let _raw = Console::enter()?;
    match (
        mode.as_deref().and_then(|s| s.to_str()),
        args.next(),
        args.next(),
    ) {
        (Some("images"), path, None) => images(path),
        (Some("keys"), None, None) => keyboard(),
        _ => bail!("usage: kitty_probe images [LOCAL.png] | keys"),
    }
}
