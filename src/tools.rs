//! The programs this tool runs and the versions it accepts of them. It never downloads
//! `wasm-bindgen` or `wasm-opt`: a missing or wrong one is an error that says what to install.

use std::io;
use std::process::{Command, Stdio};

use crate::failure::{Code, Failure};

/// The `wasm-opt` (binaryen) release this tool accepts, the one mek's app was measured with.
pub(crate) const WASM_OPT_VERSION: u32 = 126;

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
