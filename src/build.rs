//! The build: cargo for `wasm32-unknown-unknown`, `wasm-bindgen`, then `wasm-opt` if asked for.

use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::Value;

use crate::failure::{Code, Failure};

pub(crate) const TARGET: &str = "wasm32-unknown-unknown";

/// What `build` was asked to compile.
pub(crate) struct Compile<'a> {
    pub(crate) package: &'a str,
    pub(crate) bin: Option<&'a str>,
    pub(crate) features: Option<&'a str>,
    pub(crate) no_default_features: bool,
    pub(crate) profile: &'a str,
}

/// The `Cargo.lock` of the workspace the current folder is in. Cargo itself says where that is.
pub(crate) fn lockfile() -> Result<PathBuf, Failure> {
    let out = Command::new("cargo")
        .args(["locate-project", "--workspace", "--message-format", "plain"])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| Failure::new(Code::CargoNotRun, format!("cannot run cargo: {e}")))?;
    if !out.status.success() {
        return Err(Failure::new(Code::NoInput, format!("no Cargo.toml here or above: {}", String::from_utf8_lossy(&out.stderr).trim())));
    }
    let manifest = PathBuf::from(String::from_utf8_lossy(&out.stdout).trim());
    Ok(manifest.with_file_name("Cargo.lock"))
}

/// The wasm files in cargo's `compiler-artifact` messages.
fn wasm_artifacts(line: &str) -> Vec<PathBuf> {
    let Ok(message) = serde_json::from_str::<Value>(line) else { return Vec::new() };
    if message["reason"] != "compiler-artifact" {
        return Vec::new();
    }
    message["filenames"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|f| Path::new(f).extension().is_some_and(|e| e == "wasm"))
        .map(PathBuf::from)
        .collect()
}

/// Runs cargo with its output shown and `--locked`. Returns the wasm file it reports having built.
pub(crate) fn cargo(c: &Compile) -> Result<PathBuf, Failure> {
    let mut cmd = Command::new("cargo");
    cmd.args(["build", "--locked", "--target", TARGET, "-p", c.package, "--message-format", "json-render-diagnostics"]);
    if c.profile == "release" {
        cmd.arg("--release");
    } else {
        cmd.args(["--profile", c.profile]);
    }
    match c.bin {
        Some(bin) => cmd.args(["--bin", bin]),
        None => cmd.arg("--lib"),
    };
    if let Some(features) = c.features {
        cmd.args(["--features", features]);
    }
    if c.no_default_features {
        cmd.arg("--no-default-features");
    }
    // Cargo's diagnostics and progress stay on our stderr; its stdout is the JSON read below.
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| Failure::new(Code::CargoNotRun, format!("cannot run cargo: {e}")))?;
    let mut wasm = Vec::new();
    if let Some(stdout) = child.stdout.take() {
        for line in BufReader::new(stdout).lines() {
            let line = line.map_err(|e| Failure::new(Code::CargoNotRun, format!("cannot read cargo's output: {e}")))?;
            wasm.extend(wasm_artifacts(&line));
        }
    }
    let status = child.wait().map_err(|e| Failure::new(Code::CargoNotRun, format!("cannot wait for cargo: {e}")))?;
    match status.code() {
        Some(0) => {}
        Some(code) => {
            let code = u8::try_from(code).unwrap_or(1);
            return Err(Failure::passed_through(code, format!("cargo build exited with {code}")));
        }
        None => return Err(Failure::new(Code::CargoNotRun, "cargo build was killed before it had an exit code")),
    }
    wasm.sort();
    wasm.dedup();
    match wasm.as_slice() {
        [one] if one.is_file() => Ok(one.clone()),
        [one] => Err(Failure::new(Code::NoWasm, format!("cargo reported {} and there is no such file", one.display()))),
        [] => Err(Failure::new(
            Code::NoWasm,
            format!("cargo built {} for {TARGET} and reported no wasm file: is it a `cdylib` (or `--bin`)?", c.package),
        )),
        many => Err(Failure::new(
            Code::NoWasm,
            format!("cargo reported {} wasm files, {} and more: name one with --bin", many.len(), many[0].display()),
        )),
    }
}

/// Runs `wasm-bindgen` on `wasm` into `out_dir` and returns the module it wrote, `<name>_bg.wasm`.
pub(crate) fn bindgen(wasm: &Path, out_dir: &Path, name: &str, keep_names: bool) -> Result<PathBuf, Failure> {
    let mut cmd = Command::new("wasm-bindgen");
    cmd.args(["--target", "web", "--out-dir"]).arg(out_dir).args(["--out-name", name]);
    if !keep_names {
        cmd.arg("--remove-name-section");
    }
    let status = cmd
        .arg(wasm)
        .stdin(Stdio::null())
        .stdout(Stdio::from(std::io::stderr()))
        .status()
        .map_err(|e| Failure::new(Code::BindgenFailed, format!("cannot run wasm-bindgen: {e}")))?;
    if !status.success() {
        return Err(Failure::new(Code::BindgenFailed, format!("wasm-bindgen failed ({status})")));
    }
    let module = out_dir.join(format!("{name}_bg.wasm"));
    if !module.is_file() {
        return Err(Failure::new(Code::BindgenFailed, format!("wasm-bindgen succeeded and wrote no {}", module.display())));
    }
    Ok(module)
}

/// The flags mek's `web-build.sh` gives wasm-opt: what the module's own features need.
const WASM_OPT_FEATURES: [&str; 4] =
    ["--enable-bulk-memory", "--enable-nontrapping-float-to-int", "--enable-sign-ext", "--enable-reference-types"];

/// Runs `wasm-opt -O<level>` on `module`, in place.
pub(crate) fn wasm_opt(module: &Path, level: &str, keep_names: bool) -> Result<(), Failure> {
    let mut staged = module.as_os_str().to_os_string();
    staged.push(".opt");
    let staged = PathBuf::from(staged);
    let mut cmd = Command::new("wasm-opt");
    cmd.arg(format!("-O{level}"));
    if keep_names {
        cmd.arg("-g");
    }
    let status = cmd
        .args(WASM_OPT_FEATURES)
        .arg(module)
        .arg("-o")
        .arg(&staged)
        .stdin(Stdio::null())
        .stdout(Stdio::from(std::io::stderr()))
        .status()
        .map_err(|e| Failure::new(Code::OptFailed, format!("cannot run wasm-opt: {e}")))?;
    if !status.success() || !staged.is_file() {
        return Err(Failure::new(Code::OptFailed, format!("wasm-opt -O{level} failed ({status})")));
    }
    fs::rename(&staged, module).map_err(|e| Failure::new(Code::Io, format!("cannot replace {}: {e}", module.display())))
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::wasm_artifacts;

    #[test]
    fn reads_the_wasm_of_an_artifact_message() {
        let line = r#"{"reason":"compiler-artifact","package_id":"x","filenames":["/t/a.d","/t/a.wasm"],"fresh":true}"#;
        assert_eq!(wasm_artifacts(line), [PathBuf::from("/t/a.wasm")]);
    }

    #[test]
    fn other_messages_and_other_files_are_not_wasm() {
        assert_eq!(wasm_artifacts(r#"{"reason":"build-finished","success":true}"#), Vec::<PathBuf>::new());
        assert_eq!(wasm_artifacts(r#"{"reason":"compiler-artifact","filenames":["/t/liba.rlib"]}"#), Vec::<PathBuf>::new());
        assert_eq!(wasm_artifacts("not json"), Vec::<PathBuf>::new());
    }
}
