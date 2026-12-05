use anyhow::{Result, anyhow, ensure};
use std::{
    ffi::OsString,
    io::{self, Read},
    mem::size_of,
    os::windows::{
        ffi::OsStringExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
        process::{ChildExt, CommandExt},
    },
    path::{Path, PathBuf},
    process::{Child, Command},
    ptr::{null, null_mut},
};
use windows_sys::Win32::{
    Foundation::{ERROR_BROKEN_PIPE, ERROR_PIPE_NOT_CONNECTED},
    System::{
        Com::CoTaskMemFree,
        JobObjects::*,
        Pipes::PeekNamedPipe,
        SystemInformation::GetSystemDirectoryW,
        Threading::{CREATE_NO_WINDOW, CREATE_SUSPENDED, ResumeThread},
    },
    UI::Shell::{FOLDERID_ProgramFiles, SHGetKnownFolderPath},
};

pub(super) use std::os::windows::io::AsRawHandle as Pipe;

fn system_dir() -> Result<PathBuf> {
    let mut path = [0u16; 32768];
    // SAFETY: path is writable for the specified length.
    let n = unsafe { GetSystemDirectoryW(path.as_mut_ptr(), path.len() as u32) } as usize;
    ensure!(
        n > 0 && n < path.len(),
        "cannot resolve Windows system directory"
    );
    Ok(OsString::from_wide(&path[..n]).into())
}

pub(super) fn git() -> Result<PathBuf> {
    let mut ptr = null_mut();
    // SAFETY: successful calls return a NUL-terminated CoTaskMem string. Use
    // the OS-known Program Files, not user PATH, HKCU, or an env override.
    let hr = unsafe { SHGetKnownFolderPath(&FOLDERID_ProgramFiles, 0, null_mut(), &mut ptr) };
    ensure!(hr >= 0 && !ptr.is_null(), "cannot resolve Program Files");
    let mut len = 0;
    let root = unsafe {
        while *ptr.add(len) != 0 {
            len += 1;
        }
        let root = PathBuf::from(OsString::from_wide(std::slice::from_raw_parts(ptr, len)));
        CoTaskMemFree(ptr.cast());
        root.join("Git")
    };
    ["mingw64", "clangarm64", "mingw32"]
        .into_iter()
        .map(|arch| root.join(arch).join("bin/git.exe"))
        .find(|p| p.is_file())
        .ok_or_else(|| anyhow!("system Git for Windows is not installed"))
}

pub(super) fn system_program(name: &Path) -> Result<PathBuf> {
    let mut path = system_dir()?.join(name);
    if path.extension().is_none() {
        path.set_extension("exe");
    }
    Ok(path)
}

pub(super) fn check_program(program: &Path) -> Result<()> {
    ensure!(
        program
            .extension()
            .and_then(|s| s.to_str())
            .is_some_and(|s| s.eq_ignore_ascii_case("exe"))
            && program.is_file(),
        "native .exe required"
    );
    Ok(())
}

pub(super) fn configure(command: &mut Command) -> Result<()> {
    let sys = system_dir()?;
    command
        .current_dir(&sys)
        .env("PATH", &sys)
        .env("SystemRoot", sys.parent().unwrap())
        .creation_flags(CREATE_NO_WINDOW | CREATE_SUSPENDED);
    Ok(())
}

pub(super) fn start(child: &Child) -> Result<OwnedHandle> {
    // SAFETY: the primary is suspended until the job is fully configured and
    // assigned. Closing the last job handle kills the job and its descendants.
    unsafe {
        let raw = CreateJobObjectW(null(), null());
        if raw.is_null() {
            return Err(io::Error::last_os_error().into());
        }
        let job = OwnedHandle::from_raw_handle(raw);
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        if SetInformationJobObject(
            raw,
            JobObjectExtendedLimitInformation,
            (&raw const limits).cast(),
            size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        ) == 0
            || AssignProcessToJobObject(raw, child.as_raw_handle()) == 0
            || ResumeThread(child.main_thread_handle().as_raw_handle()) == u32::MAX
        {
            return Err(io::Error::last_os_error().into());
        }
        Ok(job)
    }
}

pub(super) fn prepare(_: &impl AsRawHandle) -> io::Result<()> {
    Ok(())
}

pub(super) fn read(pipe: &mut (impl Read + Pipe), buf: &mut [u8]) -> io::Result<usize> {
    let mut available = 0;
    // SAFETY: no concurrent readers. Reading only bytes already available on
    // the pipe never waits for a descendant to close its inherited write end.
    if unsafe {
        PeekNamedPipe(
            pipe.as_raw_handle(),
            null_mut(),
            0,
            null_mut(),
            &mut available,
            null_mut(),
        )
    } == 0
    {
        let e = io::Error::last_os_error();
        if matches!(
            e.raw_os_error().map(|v| v as u32),
            Some(ERROR_BROKEN_PIPE | ERROR_PIPE_NOT_CONNECTED)
        ) {
            return Ok(0);
        }
        return Err(e);
    }
    if available == 0 {
        return Err(io::ErrorKind::WouldBlock.into());
    }
    let n = buf.len().min(available as usize);
    pipe.read(&mut buf[..n])
}

pub(super) fn spawn(c: &mut Command) -> Result<Child> {
    Ok(c.spawn()?)
}

pub(super) fn finish(child: &mut Child) -> io::Result<Option<std::process::ExitStatus>> {
    child.try_wait()
}

pub(super) fn terminate(child: &mut Child) {
    let _ = child.kill();
}
