//! The programs this tool runs and the versions it accepts of them. It never downloads
//! `wasm-bindgen`, `wasm-opt` or the browser: a missing or wrong one is an error that says what to install.

use std::io;
use std::process::{Command, Stdio};

use crate::failure::{Code, Failure};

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

/// What `program --version` prints, or `None` when there is no such program on `PATH`.
fn version_line(program: &str) -> Result<Option<String>, Failure> {
    let out = match Command::new(program).arg("--version").stdin(Stdio::null()).output() {
        Ok(out) => out,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(Failure::new(Code::Io, format!("{program} --version could not run: {e}"))),
    };
    Ok(Some(String::from_utf8_lossy(&out.stdout).trim().to_string()))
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
    match version_line(BROWSER)? {
        None => Err(Failure::new(Code::BrowserMissing, format!("{BROWSER} is not on PATH; {install}"))),
        Some(line) if line == format!("Google Chrome for Testing {BROWSER_VERSION}") => Ok(()),
        Some(line) => Err(Failure::new(
            Code::BrowserVersion,
            format!("`{line}` is what {BROWSER} on PATH says it is, but this tool accepts {BROWSER_VERSION}; {install}"),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::wasm_opt_release;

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
