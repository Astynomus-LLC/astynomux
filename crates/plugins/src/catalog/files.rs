use std::{
    ffi::OsStr,
    fs,
    io::{self, Read, Write},
    path::Path,
};

use anyhow::{Context, Result, ensure};
use cap_fs_ext::{DirExt, FollowSymlinks, MetadataExt, OpenOptionsFollowExt};
use cap_std::fs::{Dir, DirBuilder, File, Metadata, OpenOptions};

pub(super) fn check_not_link(metadata: &Metadata) -> Result<()> {
    ensure!(!metadata.is_symlink(), "symbolic links are not allowed");
    #[cfg(windows)]
    {
        use cap_std::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        ensure!(
            metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
            "reparse points are not allowed"
        );
    }
    Ok(())
}

pub(crate) fn open_dir(parent: &Dir, name: &OsStr) -> Result<Dir> {
    check_not_link(&parent.symlink_metadata(name)?)?;
    let dir = parent.open_dir_nofollow(name)?;
    check_not_link(&dir.dir_metadata()?)?;
    Ok(dir)
}

pub(crate) fn directory(parent: &Dir, name: &str, private: bool) -> Result<Dir> {
    let builder = DirBuilder::new();
    #[cfg(unix)]
    let builder = {
        use cap_std::fs::DirBuilderExt;
        let mut builder = builder;
        builder.mode(0o700);
        builder
    };
    match parent.create_dir_with(name, &builder) {
        Ok(()) => (),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
        Err(e) => return Err(e.into()),
    }
    let dir = open_dir(parent, name.as_ref())
        .with_context(|| format!("opening host directory {name}"))?;
    #[cfg(unix)]
    if private {
        use cap_std::fs::PermissionsExt;
        ensure!(
            dir.dir_metadata()?.permissions().mode() & 0o077 == 0,
            "host directory '{name}' must be private (mode 0700)"
        );
    }
    #[cfg(not(unix))]
    let _ = private; // Uses the desktop user's inherited config directory ACL.
    Ok(dir)
}

fn options() -> OpenOptions {
    let mut options = OpenOptions::new();
    options.follow(FollowSymlinks::No);
    #[cfg(unix)]
    {
        use cap_std::fs::OpenOptionsExt;
        use rustix::fs::OFlags;
        options
            .mode(0o600)
            .custom_flags((OFlags::NONBLOCK | OFlags::NOCTTY).bits() as i32);
    }
    options
}

fn regular(parent: &Dir, name: &OsStr, write: bool) -> Result<File> {
    // Check before open (devices can have open side effects); check the actual
    // descriptor again before reading. O_NONBLOCK precludes a FIFO swap hang.
    let metadata = parent.symlink_metadata(name)?;
    check_not_link(&metadata)?;
    ensure!(metadata.is_file(), "not a regular file");
    let file = parent.open_with(name, options().read(true).write(write))?;
    let metadata = file.metadata()?;
    check_not_link(&metadata)?;
    ensure!(
        metadata.is_file() && metadata.nlink() == 1,
        "expected a regular file with a single link"
    );
    Ok(file)
}

/// Compare a generated file without following links, loading an unbounded old
/// copy, or requiring the old bytes to be valid text.
pub(crate) fn matches_contents(parent: &Dir, name: &str, bytes: &[u8]) -> Result<bool> {
    let mut file = regular(parent, name.as_ref(), false)?;
    if file.metadata()?.len() != bytes.len() as u64 {
        return Ok(false);
    }
    let mut buffer = [0; 4096];
    for chunk in bytes.chunks(buffer.len()) {
        let part = &mut buffer[..chunk.len()];
        file.read_exact(part)?;
        if part != chunk {
            return Ok(false);
        }
    }
    Ok(file.read(&mut buffer[..1])? == 0)
}

pub(crate) fn text(parent: &Dir, name: &OsStr, limit: usize) -> Result<String> {
    let file = regular(parent, name, false)?;
    let len = file.metadata()?.len();
    ensure!(len <= limit as u64, "file exceeds {limit} bytes");
    let mut text = String::with_capacity(len as usize);
    file.take(limit as u64 + 1).read_to_string(&mut text)?;
    ensure!(text.len() <= limit, "file exceeds {limit} bytes");
    ensure!(!text.contains('\0'), "unexpected NUL in text file");
    Ok(text)
}

pub(super) fn lock(control: &Dir) -> Result<fs::File> {
    let name = "host.lock";
    let file = match control.open_with(name, options().read(true).write(true).create_new(true)) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            regular(control, name.as_ref(), true)?
        }
        Err(e) => return Err(e.into()),
    }
    .into_std();
    file.try_lock()
        .context("cannot acquire exclusive plugin-host lock")?;
    Ok(file)
}

pub(crate) fn host_active(control: &Dir) -> Result<bool> {
    let lease = regular(control, "host.lock".as_ref(), false)?.into_std();
    match lease.try_lock_shared() {
        Ok(()) => Ok(false),
        Err(fs::TryLockError::WouldBlock) => Ok(true),
        Err(fs::TryLockError::Error(e)) => Err(e.into()),
    }
}

pub(crate) fn write_new(dir: &Dir, name: &str, data: &[u8]) -> Result<()> {
    let mut file = dir.open_with(name, options().write(true).create_new(true))?;
    file.write_all(data)?;
    file.sync_all()?;
    Ok(())
}

pub(crate) fn sync_dir(dir: &Dir) -> io::Result<()> {
    #[cfg(unix)]
    {
        // cap-std may hold an O_PATH directory. Open a readable descriptor
        // for fsync rather than assuming its capability handle supports it.
        dir.open(".")?.sync_all()
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
        Ok(())
    }
}

// Never replace even an empty destination directory, dangling link, or file
// created between the inventory check and publication. No cross-device copy.
pub(crate) fn publish(
    stage: &Dir,
    packages: &Dir,
    stage_path: &Path,
    packages_path: &Path,
    dest: &str,
) -> Result<()> {
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        use rustix::fs::{RenameFlags, renameat_with};
        let _ = (stage_path, packages_path);
        renameat_with(stage, "payload", packages, dest, RenameFlags::NOREPLACE)?;
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::MoveFileExW;
        let _ = (stage, packages);
        let wide = |p: &Path| {
            p.as_os_str()
                .encode_wide()
                .chain(Some(0))
                .collect::<Vec<_>>()
        };
        let from = wide(&stage_path.join("payload"));
        let to = wide(&packages_path.join(dest));
        // SAFETY: both paths live for this call and are NUL-terminated. No
        // REPLACE_EXISTING or COPY_ALLOWED flag: collisions and EXDEV fail.
        if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), 0) } == 0 {
            return Err(io::Error::last_os_error().into());
        }
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
    {
        anyhow::bail!("atomic installation is unsupported on this platform");
    }
    sync_dir(packages)?;
    Ok(())
}
