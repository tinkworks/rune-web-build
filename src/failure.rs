//! What a failed run says and the exit code it leaves. The codes are in the README's table.

use std::fmt;

/// An exit code of this tool's own. Cargo's own code, when it fails, is passed through as it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Code {
    /// No command was given: nothing was done.
    NoAnswer = 2,
    /// No `Cargo.toml`, or a lockfile that can't be read.
    NoInput = 3,
    /// The lockfile has no `wasm-bindgen`, or more than one version of it.
    NoBindgenInLock = 4,
    /// `wasm-bindgen` is not on `PATH`.
    BindgenMissing = 5,
    /// `wasm-bindgen` is not the lockfile's version.
    BindgenVersion = 6,
    /// Cargo could not be run, or was killed before it had an exit code.
    CargoNotRun = 7,
    /// Cargo succeeded and reported no wasm file.
    NoWasm = 8,
    /// `wasm-bindgen` failed, or wrote no module.
    BindgenFailed = 9,
    /// `wasm-opt` was asked for and is not on `PATH`.
    OptMissing = 10,
    /// `wasm-opt` is not the pinned version.
    OptVersion = 11,
    /// `wasm-opt` failed.
    OptFailed = 12,
    /// Reading or writing the bundle failed, compression included.
    Io = 13,
    /// The output folder, or the one a build works in, is something this tool didn't write, or became so during
    /// the build.
    NotOurs = 14,
    /// Another build, or a program it started, is writing to the same output folder.
    Busy = 15,
    /// A file of the bundle is larger than its limit in the budget.
    OverBudget = 16,
    /// The budget can't be read, or would leave something unchecked: it names a file the bundle doesn't have.
    BadBudget = 17,
    /// `--split` was asked for and `rune` is not on `PATH`.
    RuneMissing = 18,
    /// `rune` is not the lockfile's revision, or the lockfile doesn't say which one.
    RuneVersion = 19,
    /// `rune split` failed, or wrote something that can't be used.
    SplitFailed = 20,
    /// The browser of the boot check is not on `PATH`.
    BrowserMissing = 21,
    /// The browser on `PATH` is not the pinned version.
    BrowserVersion = 22,
    /// The browser could not be started, ended early or did not answer.
    BrowserFailed = 23,
    /// What `boot` was given is no bundle with one app to start.
    NoBundle = 24,
    /// The app panicked, threw an error nothing caught, or crashed before its first frame.
    Panicked = 25,
    /// The app drew no first frame within the time limit, or not with what was asked for.
    NoFrame = 26,
    /// WebGPU was asked for and the machine doesn't have it.
    NoWebgpu = 27,
}

#[derive(Debug)]
pub(crate) struct Failure {
    pub(crate) code: u8,
    pub(crate) message: String,
}

impl Failure {
    pub(crate) fn new(code: Code, message: impl Into<String>) -> Self {
        Self { code: code as u8, message: message.into() }
    }

    /// A child's own exit code, kept.
    pub(crate) fn passed_through(code: u8, message: impl Into<String>) -> Self {
        Self { code, message: message.into() }
    }
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}
