//! gzip and Brotli copies beside each file the browser loads, made side by side on every core. The levels are
//! mek's own (gzip 9, Brotli 11), so the bytes are comparable with its `finish.py`.

use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::panic::{self, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use brotli::enc::BrotliEncoderParams;
use flate2::{Compression, GzBuilder};

use crate::failure::{Code, Failure};

/// The files that get a compressed copy.
const EXTENSIONS: [&str; 4] = ["wasm", "js", "json", "ttf"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Codec {
    Gzip,
    Brotli,
}

#[derive(Debug)]
pub(crate) struct Sized {
    /// Relative to the bundle.
    pub(crate) path: PathBuf,
    pub(crate) raw: u64,
    pub(crate) gzip: u64,
    pub(crate) brotli: u64,
    pub(crate) gzip_time: Duration,
    pub(crate) brotli_time: Duration,
}

fn io(what: &str, path: &Path, e: &std::io::Error) -> Failure {
    Failure::new(Code::Io, format!("{what} {}: {e}", path.display()))
}

/// Every regular file under `dir` that gets a compressed copy, found before any copy is written.
fn files(dir: &Path, found: &mut Vec<PathBuf>) -> Result<(), Failure> {
    for entry in fs::read_dir(dir).map_err(|e| io("cannot read", dir, &e))? {
        let entry = entry.map_err(|e| io("cannot read", dir, &e))?;
        let path = entry.path();
        let kind = entry.file_type().map_err(|e| io("cannot read", &path, &e))?;
        if kind.is_dir() {
            files(&path, found)?;
        } else if kind.is_file() && path.extension().and_then(|e| e.to_str()).is_some_and(|e| EXTENSIONS.contains(&e)) {
            found.push(path);
        }
    }
    Ok(())
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(suffix);
    path.with_file_name(name)
}

/// Asked before each write: an error stops the work.
type Check<'a> = &'a (dyn Fn() -> Result<(), Failure> + Sync);

/// Writes the copy of `path` and returns its size and the time it took.
fn compress_one(path: &Path, codec: Codec, check: Check) -> Result<(u64, Duration), Failure> {
    let raw = fs::read(path).map_err(|e| io("cannot read", path, &e))?;
    let start = Instant::now();
    let target = with_suffix(path, if codec == Codec::Gzip { ".gz" } else { ".br" });
    check()?;
    let file = File::create(&target).map_err(|e| io("cannot write", &target, &e))?;
    let mut out = BufWriter::new(file);
    match codec {
        Codec::Gzip => {
            let mut gz = GzBuilder::new().mtime(0).write(&mut out, Compression::best());
            gz.write_all(&raw).and_then(|()| gz.finish().map(drop)).map_err(|e| io("cannot compress", path, &e))?;
        }
        Codec::Brotli => {
            let params = BrotliEncoderParams { size_hint: raw.len(), ..BrotliEncoderParams::default() };
            brotli::BrotliCompress(&mut raw.as_slice(), &mut out, &params).map_err(|e| io("cannot compress", path, &e))?;
        }
    }
    out.flush().map_err(|e| io("cannot write", &target, &e))?;
    let elapsed = start.elapsed();
    let size = fs::metadata(&target).map_err(|e| io("cannot read", &target, &e))?.len();
    Ok((size, elapsed))
}

/// Does `work` for every job, in their order, on every core. After an error or a panic no further job starts, and it
/// is the error returned: a panic must not end the process, whose exit code would then look like cargo's.
fn side_by_side<J: Sync, T: Send>(jobs: &[J], work: impl Fn(&J) -> Result<T, Failure> + Sync) -> Result<Vec<T>, Failure> {
    let next = AtomicUsize::new(0);
    let done: Mutex<Vec<T>> = Mutex::new(Vec::new());
    let failed: Mutex<Option<Failure>> = Mutex::new(None);
    let workers = thread::available_parallelism().map_or(1, usize::from).min(jobs.len());
    thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(job) = jobs.get(i) else { return };
                    if failed.lock().is_ok_and(|f| f.is_some()) {
                        return;
                    }
                    // Nothing a job was changing is used after its panic: the whole folder goes.
                    let result = panic::catch_unwind(AssertUnwindSafe(|| work(job)))
                        .unwrap_or_else(|_| Err(Failure::new(Code::Io, "a compression thread panicked; what it said is above")));
                    match result {
                        Ok(result) => {
                            if let Ok(mut done) = done.lock() {
                                done.push(result);
                            }
                        }
                        Err(e) => {
                            if let Ok(mut failed) = failed.lock() {
                                failed.get_or_insert(e);
                            }
                            return;
                        }
                    }
                }
            });
        }
    });
    if let Some(e) = failed.into_inner().ok().flatten() {
        return Err(e);
    }
    Ok(done.into_inner().unwrap_or_default())
}

/// Compresses every wasm, script, manifest and font under `dir`. Errors if there is nothing to compress.
pub(crate) fn compress_all(dir: &Path, check: Check) -> Result<Vec<Sized>, Failure> {
    let mut paths = Vec::new();
    files(dir, &mut paths)?;
    if paths.is_empty() {
        return Err(Failure::new(Code::Io, format!("nothing to compress under {}", dir.display())));
    }
    compress(dir, paths, check)
}

/// Compresses `paths`, files under `dir`, the biggest jobs first so they overlap instead of waiting in a queue
/// behind small ones.
pub(crate) fn compress(dir: &Path, mut paths: Vec<PathBuf>, check: Check) -> Result<Vec<Sized>, Failure> {
    let mut jobs = Vec::new();
    for path in &paths {
        let raw = fs::metadata(path).map_err(|e| io("cannot read", path, &e))?.len();
        jobs.push((raw, path.clone(), Codec::Gzip));
        jobs.push((raw, path.clone(), Codec::Brotli));
    }
    jobs.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));

    let done = side_by_side(&jobs, |(_, path, codec)| {
        let (size, time) = compress_one(path, *codec, check)?;
        Ok((path.clone(), *codec, size, time))
    })?;
    paths.sort();
    let mut sized = Vec::new();
    for path in paths {
        let raw = fs::metadata(&path).map_err(|e| io("cannot read", &path, &e))?.len();
        let pick = |codec| done.iter().find(|d| d.0 == path && d.1 == codec).map(|d| (d.2, d.3));
        let (Some((gzip, gzip_time)), Some((brotli, brotli_time))) = (pick(Codec::Gzip), pick(Codec::Brotli)) else {
            return Err(Failure::new(Code::Io, format!("{} was not compressed", path.display())));
        };
        let rel = path.strip_prefix(dir).unwrap_or(&path).to_path_buf();
        sized.push(Sized { path: rel, raw, gzip, brotli, gzip_time, brotli_time });
    }
    Ok(sized)
}

#[cfg(test)]
mod tests {
    use super::{Code, Failure, side_by_side};

    #[test]
    fn every_job_is_done_once() {
        let jobs: Vec<u32> = (0..100).collect();
        let mut done = side_by_side(&jobs, |job| Ok(*job)).expect("no job fails");
        done.sort_unstable();
        assert_eq!(done, jobs);
    }

    #[test]
    fn a_panic_in_one_job_is_an_error_not_the_end_of_the_process() {
        for bad in [0, 5, 9] {
            let failure = side_by_side(&(0..10).collect::<Vec<u32>>(), |job| {
                assert_ne!(*job, bad, "on purpose");
                Ok(*job)
            })
            .expect_err("a job panicked");
            assert_eq!(failure.code, Code::Io as u8, "job {bad}: {failure}");
            assert!(failure.message.contains("panicked"), "job {bad}: {failure}");
        }
    }

    #[test]
    fn the_error_of_a_job_is_kept() {
        let failure = side_by_side(&[1], |_| Err::<(), _>(Failure::new(Code::NotOurs, "moved"))).expect_err("the job failed");
        assert_eq!((failure.code, failure.message.as_str()), (Code::NotOurs as u8, "moved"));
    }
}
