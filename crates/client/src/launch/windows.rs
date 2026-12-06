//! Stable `std::process::Command` passes bInheritHandles=TRUE without a handle
//! list. Redirecting all three standard streams therefore still leaks the
//! launcher's inherited pipe writers into a long-lived daemon. Give the child
//! only NUL and, for a managed launch, its anonymous bootstrap reader.
use std::{
    ffi::OsStr,
    fs::OpenOptions,
    io::{self, PipeWriter},
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
        process::ExitStatusExt,
    },
    process::{Command, ExitStatus},
    ptr::{null, null_mut},
};
use windows_sys::Win32::{
    Foundation::{
        ERROR_INSUFFICIENT_BUFFER, HANDLE, HANDLE_FLAG_INHERIT, SetHandleInformation, WAIT_OBJECT_0,
    },
    System::Threading::{
        CREATE_NEW_CONSOLE, CreateProcessW, DeleteProcThreadAttributeList,
        EXTENDED_STARTUPINFO_PRESENT, GetExitCodeProcess, INFINITE,
        InitializeProcThreadAttributeList, LPPROC_THREAD_ATTRIBUTE_LIST,
        PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROCESS_INFORMATION, STARTF_USESHOWWINDOW,
        STARTF_USESTDHANDLES, STARTUPINFOEXW, UpdateProcThreadAttribute, WaitForSingleObject,
    },
};

fn check(ok: i32) -> io::Result<()> {
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn wide_z(s: &OsStr) -> io::Result<Vec<u16>> {
    let mut w: Vec<_> = s.encode_wide().collect();
    if w.contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "NUL in process path",
        ));
    }
    w.push(0);
    Ok(w)
}

fn command_line(command: &Command, program: &[u16]) -> io::Result<Vec<u16>> {
    const QUOTE: u16 = b'"' as u16;
    const SLASH: u16 = b'\\' as u16;
    // argv[0] is a filename, not a CRT argument. lpApplicationName is also
    // supplied separately; no PATH search or command interpreter is involved.
    let mut line = vec![QUOTE];
    line.extend_from_slice(&program[..program.len() - 1]);
    line.push(QUOTE);
    for arg in command.get_args() {
        line.extend([b' ' as u16, QUOTE]);
        let mut slashes = 0;
        for c in arg.encode_wide() {
            match c {
                0 => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "NUL in process argument",
                    ));
                }
                SLASH => slashes += 1,
                _ => {
                    // Before a literal quote: double the backslashes, then
                    // escape the quote. All other backslashes are literal.
                    let count = if c == QUOTE { slashes * 2 + 1 } else { slashes };
                    line.extend(std::iter::repeat_n(SLASH, count));
                    line.push(c);
                    slashes = 0;
                }
            }
        }
        line.extend(std::iter::repeat_n(SLASH, slashes * 2));
        line.push(QUOTE);
    }
    line.push(0);
    Ok(line)
}

struct Attributes(Vec<usize>);
impl Attributes {
    fn for_handles(handles: &[HANDLE]) -> io::Result<Self> {
        let mut size = 0;
        // SAFETY: null first queries the required buffer size; MS documents
        // ERROR_INSUFFICIENT_BUFFER as success for this sizing call.
        unsafe { InitializeProcThreadAttributeList(null_mut(), 1, 0, &mut size) };
        let err = io::Error::last_os_error();
        if err.raw_os_error() != Some(ERROR_INSUFFICIENT_BUFFER as i32) {
            return Err(err);
        }
        let mut storage = vec![0usize; size.div_ceil(size_of::<usize>())];
        let list = storage.as_mut_ptr().cast();
        // SAFETY: stable, pointer-aligned storage of at least `size` bytes.
        check(unsafe { InitializeProcThreadAttributeList(list, 1, 0, &mut size) })?;
        let owned = Self(storage);
        // SAFETY: handles and their backing array live through CreateProcessW;
        // DeleteProcThreadAttributeList runs before that array leaves scope.
        check(unsafe {
            UpdateProcThreadAttribute(
                list,
                0,
                PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
                handles.as_ptr().cast(),
                size_of_val(handles),
                null_mut(),
                null(),
            )
        })?;
        Ok(owned)
    }
    fn as_ptr(&mut self) -> LPPROC_THREAD_ATTRIBUTE_LIST {
        self.0.as_mut_ptr().cast()
    }
}
impl Drop for Attributes {
    fn drop(&mut self) {
        // SAFETY: only successfully initialized lists construct Attributes.
        unsafe { DeleteProcThreadAttributeList(self.as_ptr()) };
    }
}

pub(super) struct Child(OwnedHandle);
impl Child {
    pub(super) fn wait(self) -> io::Result<ExitStatus> {
        let handle = self.0.as_raw_handle();
        // SAFETY: owned process handle from CreateProcessW. Even after the
        // launcher has returned ready, the reaper owns this exact handle.
        if unsafe { WaitForSingleObject(handle, INFINITE) } != WAIT_OBJECT_0 {
            return Err(io::Error::last_os_error());
        }
        let mut status = 0;
        check(unsafe { GetExitCodeProcess(handle, &mut status) })?;
        Ok(ExitStatus::from_raw(status))
    }
}

pub(super) fn spawn(command: &Command, piped: bool) -> io::Result<(Child, Option<PipeWriter>)> {
    let program = wide_z(command.get_program())?;
    let mut line = command_line(command, &program)?;
    let cwd = command
        .get_current_dir()
        .map(|p| wide_z(p.as_os_str()))
        .transpose()?;
    let nul = OpenOptions::new().read(true).write(true).open(r"\\.\NUL")?;
    let pipe = piped.then(io::pipe).transpose()?;
    let output = nul.as_raw_handle();
    let input = pipe.as_ref().map_or(output, |(r, _)| r.as_raw_handle());
    let handles = [output, input];
    let handles = &handles[..if piped { 2 } else { 1 }];
    for &handle in handles {
        // SAFETY: these handles were created here solely for this spawn; no
        // ambient standard handle, lease or parent pipe flag is changed.
        check(unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) })?;
    }
    let mut attributes = Attributes::for_handles(handles)?;
    let mut info = STARTUPINFOEXW::default();
    info.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
    info.StartupInfo.dwFlags = STARTF_USESTDHANDLES | STARTF_USESHOWWINDOW;
    info.StartupInfo.hStdInput = input;
    info.StartupInfo.hStdOutput = output;
    info.StartupInfo.hStdError = output;
    // wShowWindow defaults to SW_HIDE. Keep a console for Ctrl-C/Break handlers.
    info.lpAttributeList = attributes.as_ptr();
    let mut child = PROCESS_INFORMATION::default();
    // SAFETY: terminated UTF-16 buffers, mutable command line, initialized
    // extended startup info and live whitelist. Inherit the normal environment.
    check(unsafe {
        CreateProcessW(
            program.as_ptr(),
            line.as_mut_ptr(),
            null(),
            null(),
            1,
            CREATE_NEW_CONSOLE | EXTENDED_STARTUPINFO_PRESENT,
            null(),
            cwd.as_ref().map_or(null(), |p| p.as_ptr()),
            &info.StartupInfo,
            &mut child,
        )
    })?;
    // SAFETY: successful CreateProcessW transferred both handles to us.
    let process = unsafe { OwnedHandle::from_raw_handle(child.hProcess) };
    drop(unsafe { OwnedHandle::from_raw_handle(child.hThread) });
    drop(attributes);
    Ok((Child(process), pipe.map(|(_, writer)| writer)))
}
