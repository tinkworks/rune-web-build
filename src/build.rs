//! The build: cargo for `wasm32-unknown-unknown`, `wasm-bindgen`, then `wasm-opt` if asked for.

use std::env;
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::Value;

use crate::bundle::Staging;
use crate::failure::{Code, Failure};
use crate::split;
use crate::track;

pub(crate) const TARGET: &str = "wasm32-unknown-unknown";

/// What `build` was asked to compile.
pub(crate) struct Compile<'a> {
    pub(crate) package: &'a str,
    pub(crate) bin: Option<&'a str>,
    pub(crate) features: Option<&'a str>,
    pub(crate) no_default_features: bool,
    pub(crate) profile: &'a str,
    /// With what `rune split` needs in the module ([`split::rustflags`]).
    pub(crate) split: bool,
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

/// The name, and the version if there is one, in a package as cargo writes it or takes it with `-p`: `app`,
/// `app@0.1.0`, `app:0.1.0`, `path+file:///w/app#0.1.0` (the folder's name, when the package is named like its
/// folder), `registry+https://host/index#serde@1.0.0`, or the old `app 0.1.0 (path+file:///w/app)`.
pub(crate) fn name_and_version(package: &str) -> (&str, Option<&str>) {
    if let Some((old, _)) = package.split_once(" (") {
        return old.split_once(' ').map_or((old, None), |(name, version)| (name, Some(version)));
    }
    let (source, rest) = match package.rsplit_once('#') {
        Some((source, rest)) => (source, rest),
        None if package.contains("://") => (package, ""),
        None => ("", package),
    };
    if rest.is_empty() || rest.starts_with(|c: char| c.is_ascii_digit()) {
        let path = source.split('?').next().unwrap_or_default().trim_end_matches('/');
        return (path.rsplit('/').next().unwrap_or_default(), Some(rest).filter(|v| !v.is_empty()));
    }
    rest.split_once(['@', ':']).map_or((rest, None), |(name, version)| (name, Some(version)))
}

/// Whether cargo's `package_id` is the package `asked` for with `-p`. Cargo takes the first part of a version too.
pub(crate) fn is_package(id: &str, asked: &str) -> bool {
    let ((name, version), (want, want_version)) = (name_and_version(id), name_and_version(asked));
    name == want
        && want_version.is_none_or(|want| {
            version.and_then(|v| v.strip_prefix(want)).is_some_and(|rest| rest.is_empty() || rest.starts_with(['.', '-', '+']))
        })
}

/// The wasm files in a cargo `compiler-artifact` message, only if it is the artifact asked for: the library
/// (`cdylib`) of `package`, or its binary `bin`. What a dependency built, or the package's other targets, is not it.
fn wasm_artifacts(line: &str, package: &str, bin: Option<&str>) -> Vec<PathBuf> {
    let Ok(message) = serde_json::from_str::<Value>(line) else { return Vec::new() };
    if message["reason"] != "compiler-artifact" || !message["package_id"].as_str().is_some_and(|id| is_package(id, package)) {
        return Vec::new();
    }
    let kinds: Vec<&str> = message["target"]["kind"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
    let wanted = match bin {
        Some(bin) => kinds.contains(&"bin") && message["target"]["name"] == bin,
        None => kinds.contains(&"cdylib"),
    };
    if !wanted {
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

/// Runs cargo with its output shown and `--locked`. Returns the wasm file it reports having built, and its messages
/// about what it built.
pub(crate) fn cargo(c: &Compile) -> Result<(PathBuf, Vec<Value>), Failure> {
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
    if c.split {
        let (variable, flags) = split::rustflags(env::var_os("CARGO_ENCODED_RUSTFLAGS"), env::var_os("RUSTFLAGS"));
        cmd.env(variable, flags);
    }
    // Cargo's diagnostics and progress stay on our stderr; its stdout is the JSON read below.
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| Failure::new(Code::CargoNotRun, format!("cannot run cargo: {e}")))?;
    let (mut wasm, mut messages) = (Vec::new(), Vec::new());
    if let Some(stdout) = child.stdout.take() {
        for line in BufReader::new(stdout).lines() {
            let line = line.map_err(|e| Failure::new(Code::CargoNotRun, format!("cannot read cargo's output: {e}")))?;
            wasm.extend(wasm_artifacts(&line, c.package, c.bin));
            messages.extend(track::message(&line));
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
        [one] if one.is_file() => Ok((one.clone(), messages)),
        [one] => Err(Failure::new(Code::NoWasm, format!("cargo reported {} and there is no such file", one.display()))),
        [] => Err(Failure::new(
            Code::NoWasm,
            format!(
                "cargo built {} for {TARGET} and reported no wasm file of its own: is its library a `cdylib` (or name a binary with --bin)?",
                c.package
            ),
        )),
        many => Err(Failure::new(
            Code::NoWasm,
            format!("cargo reported {} wasm files, {} and more: name one with --bin", many.len(), many[0].display()),
        )),
    }
}

/// Runs `wasm-bindgen` on `wasm` into the working folder and returns the module it wrote, `<name>_bg.wasm`. Its
/// standard input, which it doesn't read, is the lock ([`Staging::lock_for_child`]). For a `split` module it keeps
/// what the linker exported: the chunks import it.
pub(crate) fn bindgen(wasm: &Path, staging: &Staging, name: &str, keep_names: bool, split: bool) -> Result<PathBuf, Failure> {
    let out_dir = staging.dir();
    let mut cmd = Command::new("wasm-bindgen");
    cmd.args(["--target", "web", "--out-dir"]).arg(out_dir).args(["--out-name", name]);
    if !keep_names {
        cmd.arg("--remove-name-section");
    }
    if split {
        cmd.arg("--keep-lld-exports");
    }
    let status = cmd
        .arg(wasm)
        .stdin(staging.lock_for_child()?)
        .stdout(Stdio::from(std::io::stderr()))
        .status()
        .map_err(|e| Failure::new(Code::BindgenFailed, format!("cannot run wasm-bindgen: {e}")))?;
    staging.check()?;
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

/// Runs `wasm-opt -O<level>` on `module`, a file in the working folder, in place.
pub(crate) fn wasm_opt(module: &Path, staging: &Staging, level: &str, keep_names: bool) -> Result<(), Failure> {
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
        .stdin(staging.lock_for_child()?)
        .stdout(Stdio::from(std::io::stderr()))
        .status()
        .map_err(|e| Failure::new(Code::OptFailed, format!("cannot run wasm-opt: {e}")))?;
    staging.check()?;
    if !status.success() || !staged.is_file() {
        return Err(Failure::new(Code::OptFailed, format!("wasm-opt -O{level} failed ({status})")));
    }
    let name = |path: &Path| path.strip_prefix(staging.dir()).unwrap_or(path).to_path_buf();
    staging.inside(|| {
        fs::rename(name(&staged), name(module)).map_err(|e| Failure::new(Code::Io, format!("cannot replace {}: {e}", module.display())))
    })
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::{is_package, name_and_version, wasm_artifacts};

    const NONE: [PathBuf; 0] = [];

    fn message(id: &str, kind: &str, name: &str) -> String {
        format!(
            r#"{{"reason":"compiler-artifact","package_id":"{id}","target":{{"kind":["{kind}"],"name":"{name}"}},"filenames":["/t/a.d","/t/a.wasm"],"fresh":true}}"#
        )
    }

    #[test]
    fn reads_the_name_and_version_of_every_way_to_write_a_package() {
        for (package, name, version) in [
            ("app", "app", None),
            ("app@0.1", "app", Some("0.1")),
            ("app:0.1.0", "app", Some("0.1.0")),
            ("path+file:///w/app#0.1.0", "app", Some("0.1.0")),
            ("file:///w/app/", "app", None),
            ("path+file:///w/dir#app@0.1.0", "app", Some("0.1.0")),
            ("file:///w/dir#app", "app", None),
            ("registry+https://github.com/rust-lang/crates.io-index#serde@1.0.0", "serde", Some("1.0.0")),
            ("git+https://host/org/repo?rev=abc#app@0.2.0", "app", Some("0.2.0")),
            ("git+https://host/org/app?rev=a/b#0.2.0", "app", Some("0.2.0")),
            ("app 0.1.0 (path+file:///w/app)", "app", Some("0.1.0")),
            ("", "", None),
        ] {
            assert_eq!(name_and_version(package), (name, version), "{package}");
        }
    }

    #[test]
    fn a_version_is_matched_by_whole_parts() {
        let id = "path+file:///w/app#1.10.0-rc.1+b";
        for asked in ["app", "app@1", "app@1.10", "app@1.10.0", "app@1.10.0-rc.1", "app@1.10.0-rc.1+b"] {
            assert!(is_package(id, asked), "{asked}");
        }
        for asked in ["app@1.1", "app@1.10.0-rc.10", "app@10", "app-extra", "ap"] {
            assert!(!is_package(id, asked), "{asked}");
        }
    }

    #[test]
    fn reads_the_wasm_of_the_asked_for_library() {
        let line = message("path+file:///w/app#0.1.0", "cdylib", "app");
        assert_eq!(wasm_artifacts(&line, "app", None), [PathBuf::from("/t/a.wasm")]);
    }

    #[test]
    fn a_dependency_or_another_target_is_not_the_asked_for_artifact() {
        let dep = message("path+file:///w/dep#0.1.0", "cdylib", "dep");
        assert_eq!(wasm_artifacts(&dep, "app", None), NONE);
        let bin = message("path+file:///w/app#0.1.0", "bin", "tool");
        assert_eq!(wasm_artifacts(&bin, "app", None), NONE);
        let lib = message("path+file:///w/app#0.1.0", "cdylib", "app");
        assert_eq!(wasm_artifacts(&lib, "app", Some("app")), NONE);
        assert_eq!(wasm_artifacts(&bin, "app", Some("tool")), [PathBuf::from("/t/a.wasm")]);
        assert_eq!(wasm_artifacts(&bin, "app", Some("other")), NONE);
    }

    #[test]
    fn other_messages_and_other_files_are_not_wasm() {
        assert_eq!(wasm_artifacts(r#"{"reason":"build-finished","success":true}"#, "app", None), NONE);
        let rlib = r#"{"reason":"compiler-artifact","package_id":"path+file:///w/app#0.1.0","target":{"kind":["cdylib"],"name":"app"},"filenames":["/t/liba.rlib"]}"#;
        assert_eq!(wasm_artifacts(rlib, "app", None), NONE);
        assert_eq!(wasm_artifacts("not json", "app", None), NONE);
    }
}
