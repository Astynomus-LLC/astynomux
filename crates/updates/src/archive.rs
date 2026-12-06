use std::{
    collections::BTreeMap,
    fs::{File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    path::Path,
};

use anyhow::{Context, Result, ensure};
use flate2::read::MultiGzDecoder;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::Product;

pub(super) const BINARY_LIMIT: u64 = 512 * 1024 * 1024;
const TOTAL_LIMIT: u64 = 768 * 1024 * 1024;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(super) struct Fingerprint {
    pub size: u64,
    pub digest: [u8; 32],
}

pub(super) type Files = BTreeMap<String, Fingerprint>;

struct Unpack<'a> {
    dir: &'a Path,
    names: &'a [&'a str],
    total: u64,
    files: Files,
}

impl Unpack<'_> {
    fn entry(&mut self, raw: &[u8], size: u64, reader: impl Read) -> Result<()> {
        // Join a compiled-in name, never a path supplied by the archive.
        let name = self
            .names
            .iter()
            .copied()
            .find(|n| n.as_bytes() == raw)
            .context("unexpected archive entry name")?;
        ensure!(
            !self.files.contains_key(name),
            "duplicate archive entry {name}"
        );
        ensure!(
            (1..=BINARY_LIMIT).contains(&size) && size <= TOTAL_LIMIT - self.total,
            "invalid or oversized archive entry {name}"
        );
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o700);
        }
        let mut file = opts.open(self.dir.join(name))?;
        let mut source = reader.take(size + 1);
        let mut hash = Sha256::new();
        let mut written = 0;
        let mut buf = [0; 64 * 1024];
        loop {
            let n = source.read(&mut buf)?;
            if n == 0 {
                break;
            }
            written += n as u64;
            ensure!(written <= size, "archive entry exceeds declared size");
            file.write_all(&buf[..n])?;
            hash.update(&buf[..n]);
        }
        ensure!(written == size, "truncated archive entry");
        file.sync_all()?;
        self.total += size;
        self.files.insert(
            name.to_owned(),
            Fingerprint {
                size,
                digest: hash.finalize().into(),
            },
        );
        Ok(())
    }
}

pub(super) fn extract(file: &mut File, dir: &Path, product: Product) -> Result<Files> {
    file.rewind()?;
    let mut unpack = Unpack {
        dir,
        names: product.names(),
        files: Files::new(),
        total: 0,
    };
    if cfg!(windows) {
        unzip(file, &mut unpack)?;
    } else {
        untar(file, &mut unpack)?;
    }
    ensure!(
        unpack.files.len() == unpack.names.len(),
        "release archive is missing required executables"
    );
    Ok(unpack.files)
}

fn untar(file: &mut File, unpack: &mut Unpack<'_>) -> Result<()> {
    let mut tar = tar::Archive::new(MultiGzDecoder::new(file));
    for entry in tar.entries()?.raw(true) {
        let mut entry = entry?;
        ensure!(
            entry.header().entry_type().is_file() && entry.link_name_bytes().is_none(),
            "archive entry is not a plain file"
        );
        let name = entry.path_bytes().into_owned();
        unpack.entry(&name, entry.size(), &mut entry)?;
    }
    // Verify gzip trailer/CRC, refuse extra members, hidden entries or excessive zero padding.
    // tar consumes one zero block at EOF. Standard writers pad to 10 KiB.
    let mut decoder = tar.into_inner().take(64 * 1024 + 1);
    let mut tail = [0; 4096];
    let mut count = 0;
    loop {
        let n = decoder.read(&mut tail)?;
        if n == 0 {
            break;
        }
        count += n;
        ensure!(
            count <= 64 * 1024 && tail[..n].iter().all(|b| *b == 0),
            "invalid trailing tar data"
        );
    }
    ensure!(count >= 512 && count % 512 == 0, "missing tar end marker");
    Ok(())
}

// The workflow writes an ordinary single-disk, comment-free ZIP. Bound the central directory
// *before* giving it to the ZIP library, which otherwise allocates from the advertised entry count.
fn unzip(file: &mut File, unpack: &mut Unpack<'_>) -> Result<()> {
    let len = file.metadata()?.len();
    file.seek(SeekFrom::End(-42))?;
    let mut tail = [0u8; 42];
    file.read_exact(&mut tail)?;
    ensure!(&tail[..4] != b"PK\x06\x07", "ZIP64 is not a release format");
    let end = &tail[20..];
    let u16_at = |i| u16::from_le_bytes([end[i], end[i + 1]]);
    let u32_at = |i| u32::from_le_bytes(end[i..i + 4].try_into().unwrap());
    ensure!(
        &end[..8] == b"PK\x05\x06\0\0\0\0" && u16_at(20) == 0,
        "invalid ZIP end record"
    );
    ensure!(
        u16_at(8) == u16_at(10) && usize::from(u16_at(10)) == unpack.names.len(),
        "unexpected ZIP file count"
    );
    let central_size = u64::from(u32_at(12));
    let central_start = u64::from(u32_at(16));
    ensure!(
        central_size <= 64 * 1024 && central_start + central_size + 22 == len,
        "invalid ZIP central directory bounds"
    );
    file.rewind()?;
    let mut archive = zip::ZipArchive::new(file.try_clone()?)?;
    ensure!(
        archive.len() == unpack.names.len(),
        "duplicate or missing ZIP entry"
    );
    // Some ZIP producers encode a Windows link as a reparse point, not a Unix symlink.
    // Check the raw attributes and both names before trusting the library's central-directory name.
    for i in 0..archive.len() {
        let entry = archive.by_index_raw(i)?;
        let raw = entry.name_raw();
        ensure!(
            unpack.names.iter().any(|n| n.as_bytes() == raw),
            "unexpected ZIP entry name"
        );
        let data = entry.data_start();
        ensure!(
            data <= central_start && entry.compressed_size() <= central_start - data,
            "invalid ZIP data bounds"
        );
        file.seek(SeekFrom::Start(entry.central_header_start() + 38))?;
        let mut attrs = [0; 4];
        file.read_exact(&mut attrs)?;
        ensure!(
            u32::from_le_bytes(attrs) & 0x400 == 0,
            "ZIP entry is a reparse point"
        );
        file.seek(SeekFrom::Start(entry.header_start()))?;
        let mut local = [0; 30];
        file.read_exact(&mut local)?;
        let name_len = usize::from(u16::from_le_bytes([local[26], local[27]]));
        ensure!(
            &local[..4] == b"PK\x03\x04" && name_len == raw.len() && name_len <= 64,
            "invalid ZIP local header"
        );
        let mut name = [0; 64];
        file.read_exact(&mut name[..name_len])?;
        ensure!(&name[..name_len] == raw, "inconsistent ZIP entry names");
    }
    ensure!(!archive.has_overlapping_files()?, "overlapping ZIP entries");
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i)?;
        let kind = entry.unix_mode().unwrap_or(0) & 0o170000;
        ensure!(
            entry.is_file() && !entry.encrypted() && matches!(kind, 0 | 0o100000),
            "invalid ZIP entry type"
        );
        let name = entry.name_raw().to_owned();
        unpack.entry(&name, entry.size(), &mut entry)?;
    }
    Ok(())
}

pub(super) fn fingerprint(file: File, expected: &Fingerprint) -> Result<()> {
    ensure!(
        (1..=BINARY_LIMIT).contains(&expected.size) && file.metadata()?.len() == expected.size,
        "installed binary size mismatch"
    );
    let mut hash = Sha256::new();
    let n = io::copy(&mut file.take(expected.size + 1), &mut hash)?;
    ensure!(
        n == expected.size && <[u8; 32]>::from(hash.finalize()) == expected.digest,
        "installed binary SHA-256 mismatch"
    );
    Ok(())
}

#[cfg(test)]
mod tests;
