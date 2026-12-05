use anyhow::{Result, anyhow, ensure};
use std::{
    io::{self, Read},
    os::{fd::AsRawFd, unix::process::CommandExt},
    path::{Path, PathBuf},
    process::{Child, Command},
};

pub(super) use std::os::fd::AsRawFd as Pipe;

pub(super) fn git() -> Result<PathBuf> {
    Ok(PathBuf::from("/usr/bin/git"))
}

pub(super) fn system_program(name: &Path) -> Result<PathBuf> {
    ["/usr/bin", "/bin"]
        .into_iter()
        .map(|dir| Path::new(dir).join(name))
        .find(|p| p.is_file())
        .ok_or_else(|| anyhow!("program not found in system directories"))
}

pub(super) fn check_program(program: &Path) -> Result<()> {
    ensure!(program.is_file(), "executable not found");
    Ok(())
}

pub(super) fn configure(c: &mut Command) -> Result<()> {
    c.current_dir("/")
        .env("PATH", "/usr/bin:/bin")
        .process_group(0);
    Ok(())
}

pub(super) fn spawn(c: &mut Command) -> Result<Child> {
    use std::{ffi::CString, os::unix::ffi::OsStrExt, ptr};
    let argv = std::iter::once(c.get_program())
        .chain(c.get_args())
        .map(|s| CString::new(s.as_bytes()))
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let mut env = Vec::new();
    for (key, value) in c.get_envs() {
        if let Some(value) = value {
            let mut entry = key.as_bytes().to_vec();
            entry.push(b'=');
            entry.extend_from_slice(value.as_bytes());
            env.push(CString::new(entry)?);
        }
    }
    // libc execvp/posix_spawnp may implicitly invoke /bin/sh on ENOEXEC.
    // Use the kernel's literal execve semantics even for absolute user paths.
    // Only async-signal-safe work after fork: fill stack arrays, execve, errno.
    ensure!(
        argv.len() <= 64 && env.len() <= 16,
        "exec argument/environment limit"
    );
    unsafe {
        c.pre_exec(move || {
            let mut args = [ptr::null(); 65];
            let mut vars = [ptr::null(); 17];
            for (dst, s) in args.iter_mut().zip(&argv) {
                *dst = s.as_ptr();
            }
            for (dst, s) in vars.iter_mut().zip(&env) {
                *dst = s.as_ptr();
            }
            libc::execve(args[0], args.as_ptr(), vars.as_ptr());
            Err(io::Error::last_os_error())
        });
    }
    Ok(c.spawn()?)
}

pub(super) fn start(_: &Child) -> Result<()> {
    Ok(())
}

pub(super) fn prepare(pipe: &impl AsRawFd) -> io::Result<()> {
    let fd = pipe.as_raw_fd();
    // SAFETY: pipe owns the live descriptor throughout; no other reader.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub(super) fn read(pipe: &mut (impl Read + Pipe), buf: &mut [u8]) -> io::Result<usize> {
    pipe.read(buf)
}

pub(super) fn finish(child: &mut Child) -> io::Result<Option<std::process::ExitStatus>> {
    // Observe exit without reaping. The zombie pins its pgid while we stop
    // descendants that closed their pipes; never signal a recycled group id.
    // SAFETY: all-zero siginfo_t is a valid output buffer; waitid initializes
    // it on success and POSIX specifies si_signo == 0 when no child is ready.
    let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
    if unsafe {
        libc::waitid(
            libc::P_PID,
            child.id() as libc::id_t,
            &mut info,
            libc::WNOHANG | libc::WNOWAIT | libc::WEXITED,
        )
    } < 0
    {
        return Err(io::Error::last_os_error());
    }
    if info.si_signo == 0 {
        return Ok(None);
    }
    terminate(child);
    child.try_wait()
}

pub(super) fn terminate(child: &mut Child) {
    // SAFETY: this primary has not been reaped; its pid cannot be reused.
    unsafe {
        libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL);
    }
    let _ = child.kill();
}
