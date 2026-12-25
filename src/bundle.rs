//! The output folder, written whole or not at all. A build works in `<out>.partial` and renames it to `<out>`
//! only when every step is done. Once it has that folder, and the earlier bundle is not the answer
//! ([`crate::reuse`]), that bundle is removed, so a build that fails leaves no folder, never an old bundle that
//! looks like this build's.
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
//! Anything else in either place is an error, found before anything is written or removed there. So is a folder in the
//! earlier bundle that nothing can be removed from: [`removable`] tries each one before the first delete.
//!
//! Somebody can move, remove or replace either folder while a build runs. So before each write, rename and delete
//! [`holds`] looks whether the path is still a real folder with the very file in it that this build has open (the
//! same device and inode, not only the same name). If not, the build stops and leaves what is there as it is.
//! The look and the act are two steps, since the standard library has no handle on a folder to act through:
//!
//! - What this tool itself writes and deletes in a folder goes through [`inside`]: the folder is the current one
//!   meanwhile, so a link or a folder put at its path in that gap is not followed or emptied.
//! - The rename to `<out>`, and the removal of the folder once it is empty, go by its path. A swap between the look
//!   and the rename can publish a wrong folder; it is looked at again afterwards, and then it is an error.
//! - `wasm-bindgen` and `wasm-opt` get the path. It is looked at just before and just after each of them, so one of
//!   them can write into a folder that was put there while it ran, and the build then stops.
//!   If that folder is another build's, that build has no way to tell, and can publish what was written into it.
//! - Where a folder with an open file in it can't be renamed (SMB), the lock is let go for the rename. A build that takes
//!   the folder in that gap has its own file open in it, so the rename fails, or this build finds the lock taken after it.
//!   Only one that is killed in there, having emptied a part of the folder, is not noticed.
//! - If the sign alone is removed and another build takes the same folder in such a gap, one file can be hit.
//!
//! The lock is an advisory one on the sign, so it is where the build is: every way to write the same `--out`, a
//! linked parent folder included, leads to the same file. Who removes the sign removes the lock with it: another
//! build can then start, and this one stops at its next look. The system lets go of it when its last holder ends,
//! however it ends, so a killed build is not in the way of the next one.

use std::env;
use std::ffi::{OsStr, OsString};
use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Read, Write};
use std::os::unix::fs::MetadataExt;
use std::path::{self, Path, PathBuf};
use std::process::Stdio;
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use crate::failure::{Code, Failure};

/// In every folder this tool makes. An `<out>` without it is never removed or replaced.
pub(crate) const MARKER: &str = ".rune-web-build";
/// In a folder a build works in, until it is the bundle. It holds the lock; it is made first and removed last.
pub(crate) const SIGN: &str = ".rune-web-build.building";
/// Made and removed at once: in each folder of the earlier bundle, to find out whether that is allowed, and in the
/// folder a build works in, for the time.
const PROBE: &str = ".rune-web-build.probe";
/// How both files start, whichever version wrote them.
const OURS: &str = "rune-web-build ";
/// What the name of the folder a build works in ends with.
pub(crate) const PARTIAL: &str = ".partial";

/// How long [`settled`] goes on. Linux closes a file on SMB up to one second after the program did (`closetimeo`).
const SETTLE: Duration = Duration::from_secs(2);

pub(crate) struct Staging {
    /// The sign, locked until this and every copy of it is closed. `None` when nothing is left to remove.
    sign: Option<File>,
    /// Absolute, so that it is the same path inside [`inside`].
    partial: PathBuf,
    out: PathBuf,
}

/// What is at `<out>` before a build.
enum Earlier {
    Nothing,
    Empty,
    /// A bundle of ours, and its marker.
    Bundle(File),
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

/// Tries `act` again for [`SETTLE`] while it is `refused`: to SMB, a file closed a moment ago is still in the way.
#[expect(clippy::disallowed_methods, reason = "the late close of a file on SMB is no event a program can wait for")]
fn settled(refused: ErrorKind, act: impl Fn() -> io::Result<()>) -> io::Result<()> {
    let end = Instant::now() + SETTLE;
    loop {
        match act() {
            Err(e) if e.kind() == refused && Instant::now() < end => thread::sleep(Duration::from_millis(20)),
            done => return done,
        }
    }
}

/// Whether `dir` is a real folder, not a link, and its `file` is the very one that is open as `known`.
fn holds(dir: &Path, file: &str, known: &File) -> Result<bool, Failure> {
    let cannot = |e: io::Error| io("cannot read", dir, &e);
    if !present(fs::symlink_metadata(dir)).map_err(cannot)?.is_some_and(|m| m.is_dir()) {
        return Ok(false);
    }
    let Some(there) = present(fs::symlink_metadata(dir.join(file))).map_err(cannot)? else { return Ok(false) };
    let known = known.metadata().map_err(cannot)?;
    Ok((there.dev(), there.ino()) == (known.dev(), known.ino()))
}

/// An error unless `dir` [`holds`] `file`.
fn still(dir: &Path, file: &str, known: &File) -> Result<(), Failure> {
    if holds(dir, file, known)? {
        return Ok(());
    }
    Err(Failure::new(
        Code::NotOurs,
        format!("{} was moved, removed or replaced while this build used it; what is there now is left as it is", dir.display()),
    ))
}

/// Does `work` with the folder `dir` as the current one, if it [`holds`] `file`. A path without a folder then leads
/// into that very folder, whatever is put at `dir` meanwhile. The current folder is the whole process's: nothing
/// else may run beside it.
fn inside<T>(dir: &Path, file: &str, known: &File, work: impl FnOnce() -> Result<T, Failure>) -> Result<T, Failure> {
    still(dir, file, known)?;
    let start = env::current_dir().map_err(|e| Failure::new(Code::Io, format!("cannot find the current folder: {e}")))?;
    env::set_current_dir(dir).map_err(|e| io("cannot enter", dir, &e))?;
    // Entering follows a link, so look at what was entered, and that it is still what is at the path.
    let done = match holds(Path::new("."), file, known) {
        Ok(true) => still(dir, file, known).and_then(|()| work()),
        Ok(false) => still(dir, file, known).and_then(|()| Err(Failure::new(Code::NotOurs, format!("{} keeps changing", dir.display())))),
        Err(e) => Err(e),
    };
    env::set_current_dir(&start).map_err(|e| io("cannot go back to", &start, &e))?;
    done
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

/// What is at `<out>`. Somebody else's is an error.
fn earlier(out: &Path) -> Result<Earlier, Failure> {
    loop {
        let Some(mut inside) = names(out)? else { return Ok(Earlier::Nothing) };
        if inside.is_empty() {
            return Ok(Earlier::Empty);
        }
        if let Some((marker, start)) = start_of(&out.join(MARKER), OpenOptions::new().read(true))?
            && start == OURS.as_bytes()
        {
            return Ok(Earlier::Bundle(marker));
        }
        // Another build may be removing its earlier bundle right now; then this is not what was there.
        let mut now = names(out)?.unwrap_or_default();
        inside.sort();
        now.sort();
        if inside == now {
            return Err(not_ours(out, MARKER));
        }
    }
}

/// An error if something in `dir`, or in a folder under it, can't be removed because of that folder: a delete that
/// stops there would leave half of it. It is tried, since permission bits don't tell what a file system allows.
/// An empty folder is no obstacle: its parent decides.
fn removable(dir: &Path) -> io::Result<()> {
    let at = |what: &str, e: io::Error| io::Error::new(e.kind(), format!("{what} {}: {e}", dir.display()));
    let mut empty = true;
    for entry in fs::read_dir(dir).map_err(|e| at("cannot read", e))? {
        let entry = entry.map_err(|e| at("cannot read", e))?;
        empty = false;
        if entry.file_type().map_err(|e| at("cannot read", e))?.is_dir() {
            removable(&entry.path())?;
        }
    }
    if empty {
        return Ok(());
    }
    let probe = dir.join(PROBE);
    let made = OpenOptions::new().write(true).create_new(true).open(&probe).map(drop);
    tried(dir, made, || fs::remove_file(&probe))
}

/// What making the [`PROBE`] in `dir`, and then `remove`, say about that folder.
fn tried(dir: &Path, made: io::Result<()>, remove: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
    let at = |what: &str, e: io::Error| io::Error::new(e.kind(), format!("{what} {}: {e}", dir.display()));
    match made {
        // Left by a killed build: removing it tells as much.
        Err(e) if e.kind() != ErrorKind::AlreadyExists => return Err(at("cannot write in", e)),
        _ => {}
    }
    // Some folders let a file be made and not removed, an append-only one for example.
    remove().map_err(|e| at(&format!("{PROBE} can't be removed again, so it stays in"), e))
}

/// Removes what is in the folder `dir` except `last`, the file open as `known` that says the folder is ours.
fn clear(dir: &Path, last: &str, known: &File) -> Result<(), Failure> {
    let cannot = |e: io::Error| io("cannot clear", dir, &e);
    inside(dir, last, known, || {
        for entry in fs::read_dir(".").map_err(cannot)? {
            let entry = entry.map_err(cannot)?;
            let name = entry.file_name();
            if name != last {
                let folder = entry.file_type().map_err(cannot)?.is_dir();
                still(dir, last, known)?;
                present(if folder { fs::remove_dir_all(&name) } else { fs::remove_file(&name) }).map_err(cannot)?;
            }
        }
        Ok(())
    })
}

/// Empties a folder of ours. `last` goes last: a build killed in here leaves a folder the next one still knows, or
/// an empty one. The caller removes the empty folder: that fails for a link, and for a folder with something in it.
/// So `known` is closed here: a network file system keeps a removed file in the folder while somebody has it open.
fn empty(dir: &Path, last: &str, known: File) -> Result<(), Failure> {
    clear(dir, last, &known)?;
    inside(dir, last, &known, || present(fs::remove_file(last)).map(drop).map_err(|e| io("cannot clear", dir, &e)))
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
        match sign.try_lock().map_err(io::Error::from) {
            Ok(()) => {}
            // SMB says "permission denied" of a lock that is taken. The file is open for writing, so it means nothing else.
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::PermissionDenied) => {
                return Err(Failure::new(
                    Code::Busy,
                    format!(
                        "another build, or a program it started, is writing to {}; wait for it, or choose another --out",
                        partial.display()
                    ),
                ));
            }
            Err(e) => return Err(io("cannot lock", &path, &e)),
        }
        // The build that had it may have finished between our open and our lock: then this is not the sign any more.
        if !holds(partial, SIGN, &sign)? {
            continue;
        }
        let locked = sign.metadata().map_err(|e| io("cannot read", &path, &e))?;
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
    /// Takes the folder `<out>.partial`. If it or `<out>` is somebody else's, or another build has the folder, it is
    /// an error and both are as they were. The earlier bundle stays until [`Self::replace`].
    pub(crate) fn begin(out: &Path) -> Result<Self, Failure> {
        let name = out.file_name().ok_or_else(|| Failure::new(Code::NotOurs, format!("--out {} names no folder", out.display())))?;
        // Without what can follow the name: `web/` and `web/.` would lead through a link at `web`.
        let out = path::absolute(out.with_file_name(name)).map_err(|e| io("cannot find", out, &e))?;
        let mut partial = name.to_os_string();
        partial.push(PARTIAL);
        let partial = out.with_file_name(partial);
        earlier(&out)?;
        if let Some(parent) = partial.parent() {
            fs::create_dir_all(parent).map_err(|e| io("cannot create", parent, &e))?;
        }
        let sign = claim(&partial).map_err(|mut failure| {
            if failure.code != Code::Busy as u8 && matches!(earlier(&out), Ok(Earlier::Empty | Earlier::Bundle(_))) {
                failure.message.push_str(&format!(". Nothing was changed: {} is still the earlier bundle", out.display()));
            }
            failure
        })?;
        Ok(Self { sign: Some(sign), partial, out })
    }

    /// Removes the earlier bundle and makes the folder ready to build in.
    pub(crate) fn replace(self) -> Result<Self, Failure> {
        match self.prepare() {
            Ok(()) => Ok(self),
            Err(failure) => Err(self.abandon(failure)),
        }
    }

    /// Gives the folder back when the earlier bundle, which stays, is the answer.
    pub(crate) fn keep_earlier(mut self) -> Result<(), Failure> {
        self.remove()
    }

    /// Where the bundle is, or will be. Absolute.
    pub(crate) fn out(&self) -> &Path {
        &self.out
    }

    fn prepare(&self) -> Result<(), Failure> {
        clear(&self.partial, SIGN, self.sign()?)?;
        let earlier = earlier(&self.out)?;
        let there = !matches!(earlier, Earlier::Nothing);
        if let Earlier::Bundle(marker) = earlier {
            inside(&self.out, MARKER, &marker, || {
                removable(Path::new(".")).map_err(|e| {
                    let out = self.out.display();
                    Failure::new(
                        Code::Io,
                        format!("cannot remove the earlier bundle {out}: {e}. Nothing was removed from it: it is still there"),
                    )
                })
            })?;
            empty(&self.out, MARKER, marker)?;
        }
        if there {
            present(settled(ErrorKind::DirectoryNotEmpty, || fs::remove_dir(&self.out))).map_err(|e| io("cannot remove", &self.out, &e))?;
        }
        self.inside(|| {
            fs::write(MARKER, concat!("rune-web-build ", env!("CARGO_PKG_VERSION"), "\n"))
                .map_err(|e| io("cannot write", Path::new(MARKER), &e))
        })
    }

    fn sign(&self) -> Result<&File, Failure> {
        self.sign.as_ref().ok_or_else(|| Failure::new(Code::Io, format!("the build in {} is over", self.partial.display())))
    }

    pub(crate) fn dir(&self) -> &Path {
        &self.partial
    }

    /// An error if the folder is not the one this build has locked any more.
    pub(crate) fn check(&self) -> Result<(), Failure> {
        still(&self.partial, SIGN, self.sign()?)
    }

    /// Does `work` with the folder as the current one, after [`Self::check`].
    pub(crate) fn inside<T>(&self, work: impl FnOnce() -> Result<T, Failure>) -> Result<T, Failure> {
        inside(&self.partial, SIGN, self.sign()?, work).map_err(|mut failure| {
            if failure.code != Code::NotOurs as u8 {
                failure.message.push_str(&format!(" (in {})", self.partial.display()));
            }
            failure
        })
    }

    /// The time now by the clock that stamps files, which can be some milliseconds behind the system's.
    pub(crate) fn time_of_files(&self) -> Result<SystemTime, Failure> {
        self.inside(|| {
            let probe = Path::new(PROBE);
            let file = File::create(probe).map_err(|e| io("cannot create", probe, &e))?;
            let time = file.metadata().and_then(|m| m.modified()).map_err(|e| io("cannot read", probe, &e))?;
            // SMB removes no file that is open.
            drop(file);
            fs::remove_file(probe).map_err(|e| io("cannot remove", probe, &e))?;
            Ok(time)
        })
    }

    /// The lock, as the standard input of a program that writes into the folder, after [`Self::check`]. If this
    /// build is killed and that program goes on, the folder stays locked until it ends.
    pub(crate) fn lock_for_child(&self) -> Result<Stdio, Failure> {
        self.check()?;
        self.sign()?.try_clone().map(Stdio::from).map_err(|e| io("cannot share the lock on", &self.partial, &e))
    }

    /// Renames the folder to `<out>`. SMB renames no folder while a file in it is open, so if that is refused, it is
    /// tried again, for a moment, with the sign closed, which lets go of the lock. The sign is then opened and locked again, where
    /// the folder is now; if it is not the same file, or another build has it, the folder is not this build's any more.
    fn rename(&mut self) -> Result<(), Failure> {
        let rename = || fs::rename(&self.partial, &self.out);
        let cannot = |e: io::Error| io("cannot rename to", &self.out, &e);
        match rename() {
            Err(e) if e.kind() == ErrorKind::PermissionDenied => {}
            done => return done.map_err(cannot),
        }
        let known = self.sign()?.metadata().map_err(cannot)?;
        self.sign = None;
        let renamed = settled(ErrorKind::PermissionDenied, rename);
        let now = if renamed.is_ok() { &self.out } else { &self.partial };
        let again = start_of(&now.join(SIGN), OpenOptions::new().read(true).write(true))?.map(|(sign, _)| sign);
        self.sign =
            again.filter(|sign| sign.metadata().is_ok_and(|m| (m.dev(), m.ino()) == (known.dev(), known.ino())) && sign.try_lock().is_ok());
        if self.sign.is_none() {
            return Err(Failure::new(
                Code::NotOurs,
                format!("{} was taken by another build, moved or replaced at the last moment; look at what is there", now.display()),
            ));
        }
        renamed.map_err(cannot)
    }

    /// Makes the finished folder the bundle.
    pub(crate) fn publish(mut self) -> Result<(), Failure> {
        let renamed = self.check().and_then(|()| self.rename());
        if let Err(failure) = renamed {
            return Err(self.abandon(failure));
        }
        let sign = self.sign.take().ok_or_else(|| Failure::new(Code::Io, "nothing was built, so there is nothing to publish"))?;
        if !holds(&self.out, SIGN, &sign)? {
            return Err(Failure::new(
                Code::NotOurs,
                format!(
                    "{} is not the folder this build made: that was moved, removed or replaced at the last moment; look at what is there",
                    self.out.display()
                ),
            ));
        }
        // After the rename: before it, a kill in between would leave a folder that no build knows as its own.
        inside(&self.out, SIGN, &sign, || {
            present(fs::remove_file(SIGN)).map(drop).map_err(|e| io("the bundle is done, but cannot remove", &self.out.join(SIGN), &e))
        })
    }

    /// Removes the folder after `failure`, and adds to its message if that is not possible. Reading or writing that
    /// failed in a folder that is not this build's any more failed because of that, so then it is `Code::NotOurs`.
    pub(crate) fn abandon(mut self, mut failure: Failure) -> Failure {
        if let Err(left) = self.remove()
            && !failure.message.contains(&left.message)
        {
            failure.message.push_str(&format!(". Also: {left}"));
            if failure.code == Code::Io as u8 && left.code == Code::NotOurs as u8 {
                failure.code = left.code;
            }
        }
        failure
    }

    fn remove(&mut self) -> Result<(), Failure> {
        let Some(sign) = self.sign.take() else { return Ok(()) };
        empty(&self.partial, SIGN, sign)?;
        match present(fs::remove_dir(&self.partial)) {
            // The next build has taken the empty folder already.
            Err(e) if e.kind() != ErrorKind::DirectoryNotEmpty => Err(io("cannot remove", &self.partial, &e)),
            _ => Ok(()),
        }
    }
}

/// For a panic; every other way out goes through [`Staging::publish`] or [`Staging::abandon`].
impl Drop for Staging {
    fn drop(&mut self) {
        let _ = self.remove();
    }
}

/// Whether `dir` is a bundle of this tool, or a folder a build works in.
pub(crate) fn is_ours(dir: &Path) -> bool {
    let starts =
        |file| matches!(start_of(&dir.join(file), OpenOptions::new().read(true)), Ok(Some((_, start))) if start == OURS.as_bytes());
    starts(MARKER) || starts(SIGN)
}

/// Whether the name of `out` is one a build works in.
pub(crate) fn is_partial(out: &Path) -> bool {
    let name = out.file_name().map_or_default(OsStr::as_encoded_bytes);
    // Some file systems don't tell upper from lower case.
    name.to_ascii_lowercase().ends_with(PARTIAL.as_bytes())
}

#[cfg(test)]
mod tests {
    use std::io::{Error, ErrorKind};
    use std::path::Path;

    use super::{PROBE, tried};

    #[test]
    fn a_probe_that_stays_is_named_with_its_folder() {
        for made in [Ok(()), Err(Error::from(ErrorKind::AlreadyExists))] {
            let failure =
                tried(Path::new("./snippets"), made, || Err(Error::from(ErrorKind::PermissionDenied))).expect_err("it can't be removed");
            assert_eq!(failure.kind(), ErrorKind::PermissionDenied);
            let says = failure.to_string();
            assert!(says.contains(PROBE) && says.contains("./snippets"), "{says}");
        }
    }

    #[test]
    fn a_folder_nothing_can_be_made_in_is_not_said_to_have_a_probe() {
        let failure =
            tried(Path::new("./snippets"), Err(Error::from(ErrorKind::PermissionDenied)), || Ok(())).expect_err("it can't be written in");
        assert!(!failure.to_string().contains(PROBE), "{failure}");
    }
}
