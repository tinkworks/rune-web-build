//! The output folder, written whole or not at all. A build works in `<out>.partial` and renames it to `<out>`
//! only when every step is done. Once it has that folder, the earlier bundle is removed, so a build that fails
//! leaves no folder, never an old bundle that looks like this build's.
//!
//! What it may touch, and how it knows that a thing is its own:
//!
//! - `<out>`, the path the user gave: removed and replaced only if it is a real folder (no link) that is empty or
//!   whose [`MARKER`] is a regular file that starts with [`OURS`].
//! - `<out>.partial`, the only other path it uses: worked in and removed only if this build made it, or if it is a
//!   real folder that is empty or whose [`SIGN`] is a regular file that starts with [`OURS`]. A finished bundle
//!   has no sign, so one that somebody moved there is not taken for a build's left-over.
//! - Missing parent folders of `<out>` are made. Nothing else is created, opened or removed beside it.
//!
//! Anything else in either place is an error, found before anything is written or removed there.
//!
//! The lock is an advisory one on the sign, so it is where the build is: every way to write the same `--out`, a
//! linked parent folder included, leads to the same file. The system lets go of it when its last holder ends,
//! however it ends, so a killed build is not in the way of the next one.

use std::ffi::{OsStr, OsString};
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{self, ErrorKind, Read, Write};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use crate::failure::{Code, Failure};

/// In every folder this tool makes. An `<out>` without it is never removed or replaced.
const MARKER: &str = ".rune-web-build";
/// In a folder a build works in, until it is the bundle. It holds the lock; it is made first and removed last.
const SIGN: &str = ".rune-web-build.building";
/// How both files start, whichever version wrote them.
const OURS: &str = "rune-web-build ";
/// What the name of the folder a build works in ends with.
pub(crate) const PARTIAL: &str = ".partial";

pub(crate) struct Staging {
    /// The sign, locked until this and every copy of it is closed.
    sign: File,
    partial: PathBuf,
    out: PathBuf,
    published: bool,
}

fn io(what: &str, path: &Path, e: &io::Error) -> Failure {
    Failure::new(Code::Io, format!("{what} {}: {e}", path.display()))
}

/// `Ok(None)` when the thing is not there.
fn present<T>(result: io::Result<T>) -> io::Result<Option<T>> {
    match result {
        Ok(v) => Ok(Some(v)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// The names in the real folder `dir`. `None` when there is nothing there; a link or a file is `Code::NotOurs`.
fn names(dir: &Path) -> Result<Option<Vec<OsString>>, Failure> {
    let cannot = |e: io::Error| io("cannot read", dir, &e);
    match present(fs::symlink_metadata(dir)).map_err(cannot)? {
        None => return Ok(None),
        Some(meta) if !meta.is_dir() => {
            return Err(Failure::new(
                Code::NotOurs,
                format!("{} is not a folder, so this tool did not write it; move it, or choose another --out", dir.display()),
            ));
        }
        Some(_) => {}
    }
    let Some(entries) = present(fs::read_dir(dir)).map_err(cannot)? else { return Ok(None) };
    entries.map(|e| e.map(|e| e.file_name())).collect::<io::Result<_>>().map(Some).map_err(cannot)
}

fn not_ours(dir: &Path, file: &str) -> Failure {
    Failure::new(
        Code::NotOurs,
        format!("{} is not empty and has no {file} of this tool's; move it, or choose another --out", dir.display()),
    )
}

/// How the regular file `path` starts, as much as [`OURS`] is long. `None` when it is gone, or no regular file.
/// It is looked at before it is opened: opening a named pipe would wait.
fn start_of(path: &Path, options: &OpenOptions) -> Result<Option<(File, Vec<u8>)>, Failure> {
    let cannot = |e: io::Error| io("cannot read", path, &e);
    if !present(fs::symlink_metadata(path)).map_err(cannot)?.is_some_and(|m| m.is_file()) {
        return Ok(None);
    }
    let Some(file) = present(options.open(path)).map_err(cannot)? else { return Ok(None) };
    let mut start = Vec::new();
    (&file).take(OURS.len() as u64).read_to_end(&mut start).map_err(cannot)?;
    Ok(Some((file, start)))
}

/// Whether `<out>` is there and ours to replace. Absent is `false`; somebody else's is an error.
fn replaceable(out: &Path) -> Result<bool, Failure> {
    let Some(names) = names(out)? else { return Ok(false) };
    if names.is_empty() {
        return Ok(true);
    }
    match start_of(&out.join(MARKER), OpenOptions::new().read(true))? {
        Some((_, start)) if start == OURS.as_bytes() => Ok(true),
        _ => Err(not_ours(out, MARKER)),
    }
}

/// Removes what is in `dir` except the file `last`.
fn clear(dir: &Path, last: &str) -> io::Result<()> {
    for entry in present(fs::read_dir(dir))?.into_iter().flatten() {
        let entry = entry?;
        if entry.file_name() != last {
            let gone = if entry.file_type()?.is_dir() { fs::remove_dir_all(entry.path()) } else { fs::remove_file(entry.path()) };
            present(gone)?;
        }
    }
    Ok(())
}

/// Removes a folder of ours. `last`, the file that says it is ours, goes last: a build killed in here leaves a
/// folder the next one still knows, or an empty one.
fn discard(dir: &Path, last: &str) -> io::Result<()> {
    clear(dir, last)?;
    present(fs::remove_file(dir.join(last)))?;
    present(fs::remove_dir(dir)).map(drop)
}

/// Makes the folder `partial`, or takes over the one a killed build left, and returns its sign, locked. Nothing
/// in a folder that is not ours is written or removed.
fn claim(partial: &Path) -> Result<File, Failure> {
    let path = partial.join(SIGN);
    // Every turn after the first is because another build finished, or started, in between.
    loop {
        match fs::create_dir(partial) {
            Err(e) if e.kind() != ErrorKind::AlreadyExists => return Err(io("cannot create", partial, &e)),
            _ => {}
        }
        let Some(inside) = names(partial)? else { continue };
        if inside.is_empty() {
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Err(e) if !matches!(e.kind(), ErrorKind::AlreadyExists | ErrorKind::NotFound) => {
                    return Err(io("cannot create", &path, &e));
                }
                _ => {}
            }
        } else if !inside.iter().any(|n| n == SIGN) {
            return Err(not_ours(partial, SIGN));
        }
        // Never truncated: what it says is how we know it.
        let Some((mut sign, start)) = start_of(&path, OpenOptions::new().read(true).write(true))? else {
            if fs::symlink_metadata(&path).is_ok_and(|m| !m.is_file()) {
                return Err(not_ours(partial, SIGN));
            }
            continue;
        };
        if !start.is_empty() && start != OURS.as_bytes() {
            return Err(not_ours(partial, SIGN));
        }
        match sign.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                return Err(Failure::new(
                    Code::Busy,
                    format!(
                        "another build, or a program it started, is writing to {}; wait for it, or choose another --out",
                        partial.display()
                    ),
                ));
            }
            Err(TryLockError::Error(e)) => return Err(io("cannot lock", &path, &e)),
        }
        // The build that had it may have finished between our open and our lock: then this is not the sign any more.
        let locked = sign.metadata().map_err(|e| io("cannot read", &path, &e))?;
        let Some(there) = present(fs::symlink_metadata(&path)).map_err(|e| io("cannot read", &path, &e))? else { continue };
        if (there.dev(), there.ino()) != (locked.dev(), locked.ino()) {
            continue;
        }
        if locked.len() == 0 {
            // Made just now, or by a build killed before it wrote this. Such a build had done nothing else.
            if names(partial)?.is_some_and(|n| n.len() > 1) {
                return Err(not_ours(partial, SIGN));
            }
            let says = concat!("rune-web-build ", env!("CARGO_PKG_VERSION"), " is building here\n");
            sign.write_all(says.as_bytes()).map_err(|e| io("cannot write", &path, &e))?;
        }
        return Ok(sign);
    }
}

impl Staging {
    /// Takes the folder `<out>.partial`, then removes the earlier bundle. If either is somebody else's, or another
    /// build has the folder, it is an error and both are as they were.
    pub(crate) fn begin(out: &Path) -> Result<Self, Failure> {
        let name = out.file_name().ok_or_else(|| Failure::new(Code::NotOurs, format!("--out {} names no folder", out.display())))?;
        let mut partial = name.to_os_string();
        partial.push(PARTIAL);
        let partial = out.with_file_name(partial);
        if let Some(parent) = partial.parent() {
            fs::create_dir_all(parent).map_err(|e| io("cannot create", parent, &e))?;
        }
        let sign = claim(&partial).map_err(|mut failure| {
            if failure.code != Code::Busy as u8 && names(out).is_ok_and(|n| n.is_some()) && replaceable(out).is_ok() {
                failure.message.push_str(&format!(". Nothing was changed: {} is still the earlier bundle", out.display()));
            }
            failure
        })?;
        let staging = Self { sign, partial, out: out.to_path_buf(), published: false };
        clear(&staging.partial, SIGN).map_err(|e| io("cannot clear", &staging.partial, &e))?;
        if replaceable(out)? {
            discard(out, MARKER).map_err(|e| io("cannot remove", out, &e))?;
        }
        let marker = staging.partial.join(MARKER);
        fs::write(&marker, concat!("rune-web-build ", env!("CARGO_PKG_VERSION"), "\n")).map_err(|e| io("cannot write", &marker, &e))?;
        Ok(staging)
    }

    pub(crate) fn dir(&self) -> &Path {
        &self.partial
    }

    /// The lock, as the standard input of a program that writes into the folder. If this build is killed and that
    /// program goes on, the folder stays locked until it ends.
    pub(crate) fn lock_for_child(&self) -> Result<Stdio, Failure> {
        self.sign.try_clone().map(Stdio::from).map_err(|e| io("cannot share the lock on", &self.partial, &e))
    }

    /// Makes the finished folder the bundle.
    pub(crate) fn publish(mut self) -> Result<(), Failure> {
        fs::rename(&self.partial, &self.out).map_err(|e| io("cannot rename to", &self.out, &e))?;
        self.published = true;
        // After the rename: before it, a kill in between would leave a folder that no build knows as its own.
        let sign = self.out.join(SIGN);
        present(fs::remove_file(&sign)).map_err(|e| io("the bundle is done, but cannot remove", &sign, &e))?;
        Ok(())
    }
}

impl Drop for Staging {
    fn drop(&mut self) {
        if !self.published {
            let _ = discard(&self.partial, SIGN);
        }
    }
}

/// Whether the name of `out` is one a build works in.
pub(crate) fn is_partial(out: &Path) -> bool {
    let name = out.file_name().map_or_default(OsStr::as_encoded_bytes);
    // Some file systems don't tell upper from lower case.
    name.to_ascii_lowercase().ends_with(PARTIAL.as_bytes())
}
