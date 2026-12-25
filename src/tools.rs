//! The programs this tool runs and the versions it accepts of them. It never downloads
//! `wasm-bindgen`, `wasm-opt`, `rune` or the browser: a missing or wrong one is an error that says what to install.

use std::env;
use std::ffi::OsStr;
use std::io;
use std::path::{self, PathBuf};
use std::process::{Command, Output, Stdio};

use crate::failure::{Code, Failure};
use crate::lockfile;

/// The `wasm-opt` (binaryen) release this tool accepts, the one mek's app was measured with.
pub(crate) const WASM_OPT_VERSION: u32 = 126;

/// The browser of the boot check, as it is called in its archive.
pub(crate) const BROWSER: &str = "chrome-headless-shell";
/// The release of it this tool accepts. A bump changes the SHA-256s below and `ci.yml` with it.
pub(crate) const BROWSER_VERSION: &str = "159.0.8154.112";

/// The browser's archive for this machine: its platform there, and the SHA-256.
const BROWSER_ARCHIVE: Option<(&str, &str)> = if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
    Some(("linux64", "698e182d4e1144476a76e1453057a7cd8b4a5532270ff8813942df620b02a802"))
} else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
    Some(("linux-arm64", "c9133d3f2ab193c266b6b5611e65d30813c8168896e15d00440df4030757bd00"))
} else if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
    Some(("mac-arm64", "8f64b835cbc04ab0a6f6cf014fcf5b1acd97bc386045e96d5e3d8fddc9714a54"))
} else {
    None
};

/// `program --version`, or `None` when there is no such program on `PATH`.
fn run_version(program: impl AsRef<OsStr>) -> Result<Option<Output>, Failure> {
    let program = program.as_ref();
    let out = match Command::new(program).arg("--version").stdin(Stdio::null()).output() {
        Ok(out) => out,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(Failure::new(Code::Io, format!("{} --version could not run: {e}", program.display()))),
    };
    Ok(Some(out))
}

/// The line `program --version` prints.
fn line_of(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// What `program --version` prints, or `None` when there is no such program on `PATH`.
fn version_line(program: impl AsRef<OsStr>) -> Result<Option<String>, Failure> {
    Ok(run_version(program)?.as_ref().map(line_of))
}

/// `wasm-bindgen` at exactly `want`, the lockfile's version.
pub(crate) fn check_bindgen(want: &str) -> Result<(), Failure> {
    let install = format!("install it with: cargo install wasm-bindgen-cli --version {want} --locked");
    match version_line("wasm-bindgen")? {
        None => Err(Failure::new(Code::BindgenMissing, format!("wasm-bindgen is not on PATH; the lockfile pins {want}; {install}"))),
        Some(line) if line == format!("wasm-bindgen {want}") => Ok(()),
        Some(line) => {
            Err(Failure::new(Code::BindgenVersion, format!("`{line}` is on PATH but the lockfile pins wasm-bindgen {want}; {install}")))
        }
    }
}

/// The release number in `wasm-opt version 126 (version_126)`.
fn wasm_opt_release(line: &str) -> Option<u32> {
    line.strip_prefix("wasm-opt version ")?.split_whitespace().next()?.parse().ok()
}

/// `wasm-opt` at the pinned release. Called only when a level was asked for.
pub(crate) fn check_wasm_opt() -> Result<(), Failure> {
    let install = format!(
        "install binaryen version_{WASM_OPT_VERSION}: https://github.com/WebAssembly/binaryen/releases/tag/version_{WASM_OPT_VERSION}"
    );
    match version_line("wasm-opt")? {
        None => Err(Failure::new(Code::OptMissing, format!("wasm-opt is not on PATH, and an --opt level was asked for; {install}"))),
        Some(line) if wasm_opt_release(&line) == Some(WASM_OPT_VERSION) => Ok(()),
        Some(line) => Err(Failure::new(
            Code::OptVersion,
            format!("`{line}` is on PATH but this tool accepts wasm-opt version {WASM_OPT_VERSION}; {install}"),
        )),
    }
}

/// The browser at the pinned version.
pub(crate) fn check_browser() -> Result<(), Failure> {
    let install = match BROWSER_ARCHIVE {
        Some((platform, sha256)) => format!(
            "unpack this archive and put its folder on PATH, after checking its SHA-256, {sha256}: \
             https://storage.googleapis.com/chrome-for-testing-public/{BROWSER_VERSION}/{platform}/{BROWSER}-{platform}.zip"
        ),
        None => "there is no pinned archive of it for this machine".to_string(),
    };
    let Some(out) = run_version(BROWSER)? else {
        return Err(Failure::new(Code::BrowserMissing, format!("{BROWSER} is not on PATH; {install}")));
    };
    // One that can't start, for example without a library it needs, says no version. Installing it again doesn't help.
    if !out.status.success() {
        let said = String::from_utf8_lossy(&out.stderr);
        return Err(Failure::new(Code::BrowserFailed, format!("{BROWSER} --version failed ({}): {}", out.status, said.trim())));
    }
    match line_of(&out) {
        line if line == format!("Google Chrome for Testing {BROWSER_VERSION}") => Ok(()),
        line => Err(Failure::new(
            Code::BrowserVersion,
            format!("`{line}` is what {BROWSER} on PATH says it is, but this tool accepts {BROWSER_VERSION}; {install}"),
        )),
    }
}

/// The revision in `rune 0.0.1 (85ff08c8e227)`: the first 12 digits.
fn rune_revision(line: &str) -> Option<&str> {
    let revision = line.strip_prefix("rune ")?.split_once('(')?.1.strip_suffix(')')?;
    (revision.len() >= 7 && revision.chars().all(|c| c.is_ascii_hexdigit())).then_some(revision)
}

/// `rune` at the revision the lockfile pins, and what to say of it in the report. Called only for a split build.
/// The path, since it is run without a `PATH`.
pub(crate) fn check_rune(lock: &str) -> Result<(PathBuf, String), Failure> {
    let wrong = |message: String| Err(Failure::new(Code::RuneVersion, message));
    let source = match lockfile::sources_of(lock, "rune").as_slice() {
        [one] => one.clone(),
        [] => return wrong("Cargo.lock has no rune: --split is for an app that uses Rune's split points".to_string()),
        many => return wrong(format!("Cargo.lock has {} packages called rune: there must be one", many.len())),
    };
    let Some(path) = env::var_os("PATH").and_then(|path| env::split_paths(&path).map(|dir| dir.join("rune")).find(|p| p.is_file())) else {
        return Err(Failure::new(
            Code::RuneMissing,
            "rune is not on PATH, and --split was asked for; build it in a checkout of the Rune revision in Cargo.lock: cargo build --locked --release -p rune-cli",
        ));
    };
    let path = path::absolute(&path).map_err(|e| Failure::new(Code::Io, format!("cannot find {}: {e}", path.display())))?;
    let line = version_line(&path)?.unwrap_or_default();
    let pinned = match source.as_deref().map(|s| s.rsplit_once('#')) {
        // A Rune in the same workspace, or at a path: the lockfile says nothing of its revision.
        None => return Ok((path, format!("{line}; Cargo.lock has rune from a path, so its revision was not checked"))),
        Some(Some((_, commit))) => commit,
        Some(None) => return wrong("Cargo.lock has rune from a place without a revision, so no `rune` can be told to fit".to_string()),
    };
    match rune_revision(&line) {
        Some(revision) if pinned.starts_with(revision) => Ok((path, format!("{revision}, the lockfile's"))),
        _ => wrong(format!(
            "`{line}` is on PATH but the lockfile pins Rune {pinned}; build it in a checkout of that revision: cargo build --locked --release -p rune-cli"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::{rune_revision, wasm_opt_release};

    #[test]
    fn reads_the_revision_of_rune() {
        assert_eq!(rune_revision("rune 0.0.1 (85ff08c8e227)"), Some("85ff08c8e227"));
        for none in ["", "rune 0.0.1", "rune 0.0.1 ()", "rune 0.0.1 (8)", "rune 0.0.1 (unknown-rev)", "other 0.0.1 (85ff08c8e227)"] {
            assert_eq!(rune_revision(none), None, "{none}");
        }
    }

    #[test]
    fn reads_the_release_number() {
        assert_eq!(wasm_opt_release("wasm-opt version 126 (version_126)"), Some(126));
        assert_eq!(wasm_opt_release("wasm-opt version 119"), Some(119));
    }

    #[test]
    fn anything_else_is_no_release() {
        assert_eq!(wasm_opt_release(""), None);
        assert_eq!(wasm_opt_release("wasm-opt version abc"), None);
        assert_eq!(wasm_opt_release("wasm-bindgen 0.2.129"), None);
    }
}
