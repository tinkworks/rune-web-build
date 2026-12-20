//! The output folder, written whole or not at all. A build works in `<out>.partial` and renames it to `<out>`
//! only when every step is done. Before it checks anything, the earlier bundle is removed, so a failed build
//! leaves no folder, never an old bundle that looks like this build's. One build at a time holds `<out>.lock`.

use std::fs::{self, File, TryLockError};
use std::path::{Path, PathBuf};

use crate::failure::{Code, Failure};

/// Written first into every folder this tool makes. A folder without it is never removed or replaced.
pub(crate) const MARKER: &str = ".rune-web-build";

pub(crate) struct Staging {
    /// Holds the advisory lock on `<out>.lock` until the build ends; closing it releases the lock.
    _lock: File,
    partial: PathBuf,
    out: PathBuf,
    published: bool,
}

fn io(what: &str, path: &Path, e: &std::io::Error) -> Failure {
    Failure::new(Code::Io, format!("{what} {}: {e}", path.display()))
}

/// Whether `dir` exists (`true`) and is ours to remove: it has the marker or is empty. Absent is `false`;
/// anything else is an error.
fn removable(dir: &Path) -> Result<bool, Failure> {
    let meta = match fs::symlink_metadata(dir) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(io("cannot read", dir, &e)),
        Ok(meta) => meta,
    };
    if meta.is_dir() {
        let empty = fs::read_dir(dir).map_err(|e| io("cannot read", dir, &e))?.next().is_none();
        if empty || dir.join(MARKER).is_file() {
            return Ok(true);
        }
    }
    Err(Failure::new(
        Code::NotOurs,
        format!("{} is not a folder this tool wrote (it has no {MARKER}) and is not empty; choose another --out", dir.display()),
    ))
}

impl Staging {
    /// Takes the lock on `out`, clears the earlier bundle and any left-over partial one, and makes an empty
    /// partial folder. Another build holding the lock is an error; so is a folder that is not ours.
    pub(crate) fn begin(out: &Path) -> Result<Self, Failure> {
        let name = out.file_name().ok_or_else(|| Failure::new(Code::NotOurs, format!("--out {} names no folder", out.display())))?;
        let beside = |suffix: &str| {
            let mut n = name.to_os_string();
            n.push(suffix);
            out.with_file_name(n)
        };
        let partial = beside(".partial");
        let lock_path = beside(".lock");
        if let Some(parent) = lock_path.parent() {
            fs::create_dir_all(parent).map_err(|e| io("cannot create", parent, &e))?;
        }
        let lock = File::create(&lock_path).map_err(|e| io("cannot write", &lock_path, &e))?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                return Err(Failure::new(
                    Code::Busy,
                    format!(
                        "another build is writing to {} (it holds {}); wait for it, or choose another --out",
                        out.display(),
                        lock_path.display()
                    ),
                ));
            }
            Err(TryLockError::Error(e)) => return Err(io("cannot lock", &lock_path, &e)),
        }
        let have_out = removable(out)?;
        let have_partial = removable(&partial)?;
        if have_out {
            fs::remove_dir_all(out).map_err(|e| io("cannot remove", out, &e))?;
        }
        if have_partial {
            fs::remove_dir_all(&partial).map_err(|e| io("cannot remove", &partial, &e))?;
        }
        fs::create_dir_all(&partial).map_err(|e| io("cannot create", &partial, &e))?;
        let staging = Self { _lock: lock, partial, out: out.to_path_buf(), published: false };
        let marker = staging.partial.join(MARKER);
        fs::write(&marker, concat!("rune-web-build ", env!("CARGO_PKG_VERSION"), "\n")).map_err(|e| io("cannot write", &marker, &e))?;
        Ok(staging)
    }

    pub(crate) fn dir(&self) -> &Path {
        &self.partial
    }

    /// Makes the finished folder the bundle.
    pub(crate) fn publish(mut self) -> Result<(), Failure> {
        fs::rename(&self.partial, &self.out).map_err(|e| io("cannot rename to", &self.out, &e))?;
        self.published = true;
        Ok(())
    }
}

impl Drop for Staging {
    fn drop(&mut self) {
        if !self.published {
            let _ = fs::remove_dir_all(&self.partial);
        }
    }
}
