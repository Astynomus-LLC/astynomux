use anyhow::{Result, anyhow, ensure};
use serde::Deserialize;
use serde_json::Value;
use std::{
    cell::RefCell,
    collections::BTreeMap,
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
};
use tempfile::NamedTempFile;

const BYTES: usize = 256 * 1024;
const KEYS: usize = 128;

enum Writes {
    Live,
    // Latest quota-checked JSON, including writes from the initial agent cut.
    Staged(Option<Vec<u8>>),
}

pub(super) struct Store {
    path: PathBuf,
    values: RefCell<BTreeMap<String, Value>>,
    writes: RefCell<Writes>,
}

fn key_ok(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && s != "."
        && s != ".."
        && !s.contains(['/', '\\'])
        && !s.chars().any(char::is_control)
}

fn ordinary(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // Junctions and other reparse points are not always Rust symlinks.
        if meta.file_attributes()
            & windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT
            != 0
        {
            return false;
        }
    }
    !meta.is_symlink()
}

impl Store {
    pub(super) fn open(root: &Path, id: &str, staged: bool) -> Result<Self> {
        let dir = root.symlink_metadata()?;
        ensure!(
            ordinary(&dir) && dir.is_dir(),
            "invalid plugin state directory"
        );
        // Only the host-validated portable id participates in the filename.
        // Keys are JSON members, never paths. The catalog holds the writer lock.
        let path = root.join(format!("{id}.json"));
        let values: BTreeMap<String, Value> = match path.symlink_metadata() {
            Err(e) if e.kind() == io::ErrorKind::NotFound => BTreeMap::new(),
            Err(e) => return Err(e.into()),
            Ok(meta) => {
                ensure!(
                    ordinary(&meta) && meta.is_file() && meta.len() <= BYTES as u64,
                    "invalid plugin store"
                );
                let mut options = fs::OpenOptions::new();
                options.read(true);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::OpenOptionsExt;
                    options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
                }
                #[cfg(windows)]
                {
                    use std::os::windows::fs::OpenOptionsExt;
                    options.custom_flags(
                        windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT,
                    );
                }
                let file = options.open(&path)?;
                let meta = file.metadata()?;
                ensure!(
                    ordinary(&meta) && meta.is_file() && meta.len() <= BYTES as u64,
                    "invalid plugin store"
                );
                #[cfg(unix)]
                {
                    use std::os::unix::fs::MetadataExt;
                    ensure!(meta.nlink() == 1, "linked plugin store");
                }
                #[cfg(windows)]
                {
                    use std::os::windows::io::AsRawHandle;
                    use windows_sys::Win32::Storage::FileSystem::{
                        BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
                    };
                    let mut info = BY_HANDLE_FILE_INFORMATION::default();
                    // SAFETY: file owns the live handle and info is writable.
                    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
                        return Err(io::Error::last_os_error().into());
                    }
                    ensure!(info.nNumberOfLinks == 1, "linked plugin store");
                }
                let mut bytes = Vec::with_capacity(meta.len() as usize);
                file.take(BYTES as u64 + 1).read_to_end(&mut bytes)?;
                ensure!(bytes.len() <= BYTES, "plugin store too large");
                serde_json::from_slice(&bytes).map_err(|_| anyhow!("invalid plugin store JSON"))?
            }
        };
        ensure!(
            values.len() <= KEYS && values.keys().all(|k| key_ok(k)),
            "invalid plugin store keys"
        );
        Ok(Self {
            path,
            values: RefCell::new(values),
            writes: RefCell::new(if staged {
                Writes::Staged(None)
            } else {
                Writes::Live
            }),
        })
    }

    pub(super) fn root(&self) -> &Path {
        self.path.parent().unwrap()
    }

    pub(super) fn get(&self, key: Value) -> Result<Value> {
        let key = key
            .as_str()
            .filter(|k| key_ok(k))
            .ok_or_else(|| anyhow!("invalid storage key"))?;
        Ok(self
            .values
            .borrow()
            .get(key)
            .cloned()
            .unwrap_or(Value::Null))
    }

    pub(super) fn set(&self, input: Value) -> Result<Value> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Set {
            key: String,
            value: Value,
        }
        let Set { key, value } =
            serde_json::from_value(input).map_err(|_| anyhow!("expected storage key and value"))?;
        ensure!(key_ok(&key), "invalid storage key");
        let mut values = self.values.borrow_mut();
        ensure!(
            values.len() < KEYS || values.contains_key(&key),
            "storage key quota exceeded"
        );
        let old = values.insert(key.clone(), value);
        if let Err(error) = self.save(&values) {
            if let Some(old) = old {
                values.insert(key, old);
            } else {
                values.remove(&key);
            }
            return Err(error);
        }
        Ok(Value::Null)
    }

    fn save(&self, values: &BTreeMap<String, Value>) -> Result<()> {
        // Bound serialized bytes (including JSON escaping), not just string
        // lengths. Reject before opening a temporary file or replacing the store.
        struct Limited(Vec<u8>);
        impl Write for Limited {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                if bytes.len() > BYTES - self.0.len() {
                    return Err(io::Error::other("storage byte quota exceeded"));
                }
                self.0.extend_from_slice(bytes);
                Ok(bytes.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let mut encoded = Limited(Vec::new());
        serde_json::to_writer(&mut encoded, values)?;
        if let Writes::Staged(pending) = &mut *self.writes.borrow_mut() {
            *pending = Some(encoded.0);
            return Ok(());
        }
        self.persist(&encoded.0)
    }

    pub(super) fn commit(&self) -> Result<()> {
        if let Writes::Staged(Some(bytes)) = self.writes.replace(Writes::Live) {
            self.persist(&bytes)?;
        }
        Ok(())
    }

    fn persist(&self, bytes: &[u8]) -> Result<()> {
        let mut file = NamedTempFile::new_in(self.root())?;
        file.write_all(bytes)?;
        file.as_file().sync_all()?;
        file.persist(&self.path)?;
        Ok(())
    }
}
