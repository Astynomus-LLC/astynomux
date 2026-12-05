//! Raw PTY input shared by the interactive CLI and terminal protocol probes.
use std::io::{self, IsTerminal};
pub fn read_keyboard(mut accept: impl FnMut(&[u8]) -> io::Result<bool>) -> io::Result<()> {
    use std::io::Read;
    #[cfg(windows)]
    if io::stdin().is_terminal() {
        return platform::read_console(accept);
    }
    let mut input = io::stdin().lock();
    let mut buf = [0; 8192];
    loop {
        let n = match input.read(&mut buf) {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            result => result?,
        };
        if n == 0 || !accept(&buf[..n])? {
            return Ok(());
        }
    }
}

pub use platform::Console;

#[cfg(unix)]
mod platform {
    use super::*;
    use rustix::termios::{OptionalActions, Termios, tcgetattr, tcsetattr};

    pub struct Console(Option<Termios>);

    impl Console {
        pub fn enter() -> io::Result<Self> {
            let input = io::stdin();
            if !input.is_terminal() {
                return Ok(Self(None));
            }
            let saved = tcgetattr(&input)?;
            let mut raw = saved.clone();
            raw.make_raw();
            tcsetattr(&input, OptionalActions::Now, &raw)?;
            Ok(Self(Some(saved)))
        }
    }

    impl Drop for Console {
        fn drop(&mut self) {
            if let Some(saved) = &self.0 {
                let _ = tcsetattr(io::stdin(), OptionalActions::Now, saved);
            }
        }
    }
}

#[cfg(windows)]
mod platform {
    use super::*;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::System::Console::{
        ENABLE_ECHO_INPUT, ENABLE_EXTENDED_FLAGS, ENABLE_LINE_INPUT, ENABLE_PROCESSED_INPUT,
        ENABLE_PROCESSED_OUTPUT, ENABLE_QUICK_EDIT_MODE, ENABLE_VIRTUAL_TERMINAL_INPUT,
        ENABLE_VIRTUAL_TERMINAL_PROCESSING, GetConsoleMode, ReadConsoleW, SetConsoleMode,
    };

    // std::io::Stdin treats console Ctrl-Z as EOF, even outside cooked mode.
    // Read the VT input stream directly so SUB (like ETX) reaches the child.
    pub(super) fn read_console(
        mut accept: impl FnMut(&[u8]) -> io::Result<bool>,
    ) -> io::Result<()> {
        let input = io::stdin();
        let mut wide = [0u16; 2048];
        let mut carried = 0;
        let mut utf8 = String::with_capacity(3 * wide.len());
        loop {
            let dst = &mut wide[carried..];
            let mut count = 0;
            // SAFETY: input is a live console handle; `dst` has room for the
            // specified number of UTF-16 code units and count is writable.
            if unsafe {
                ReadConsoleW(
                    input.as_raw_handle(),
                    dst.as_mut_ptr().cast(),
                    dst.len() as u32,
                    &mut count,
                    std::ptr::null(),
                )
            } == 0
            {
                return Err(io::Error::last_os_error());
            }
            if count == 0 {
                return Ok(());
            }
            let n = carried + count as usize;
            let last = wide[n - 1];
            carried = usize::from((0xD800..=0xDBFF).contains(&last));
            utf8.clear();
            for scalar in char::decode_utf16(wide[..n - carried].iter().copied()) {
                utf8.push(scalar.unwrap_or(char::REPLACEMENT_CHARACTER));
            }
            if !utf8.is_empty() && !accept(utf8.as_bytes())? {
                return Ok(());
            }
            wide[0] = last;
        }
    }

    fn get_mode(console: &impl AsRawHandle) -> io::Result<u32> {
        let mut mode = 0;
        // SAFETY: the caller borrows a live stdio handle and mode is writable.
        if unsafe { GetConsoleMode(console.as_raw_handle(), &mut mode) } == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(mode)
        }
    }

    fn set_mode(console: &impl AsRawHandle, mode: u32) -> io::Result<()> {
        // SAFETY: the caller borrows a live stdio handle for the entire call.
        if unsafe { SetConsoleMode(console.as_raw_handle(), mode) } == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    #[derive(Default)]
    pub struct Console {
        input: Option<u32>,
        output: Option<u32>,
    }

    impl Console {
        pub fn enter() -> io::Result<Self> {
            let mut saved = Self::default();
            let stdout = io::stdout();
            if stdout.is_terminal() {
                let mode = get_mode(&stdout)?;
                set_mode(
                    &stdout,
                    mode | ENABLE_PROCESSED_OUTPUT | ENABLE_VIRTUAL_TERMINAL_PROCESSING,
                )?;
                saved.output = Some(mode);
            }
            let stdin = io::stdin();
            if stdin.is_terminal() {
                let mode = get_mode(&stdin)?;
                set_mode(
                    &stdin,
                    (mode
                        & !(ENABLE_LINE_INPUT
                            | ENABLE_ECHO_INPUT
                            | ENABLE_PROCESSED_INPUT
                            | ENABLE_QUICK_EDIT_MODE))
                        | ENABLE_EXTENDED_FLAGS
                        | ENABLE_VIRTUAL_TERMINAL_INPUT,
                )?;
                saved.input = Some(mode);
            }
            Ok(saved)
        }
    }

    impl Drop for Console {
        fn drop(&mut self) {
            if let Some(mode) = self.input {
                let _ = set_mode(&io::stdin(), mode);
            }
            if let Some(mode) = self.output {
                let _ = set_mode(&io::stdout(), mode);
            }
        }
    }
}
