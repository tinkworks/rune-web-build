//! Runs the built binary the way CI does. Fake `cargo`, `wasm-bindgen` and `wasm-opt` programs stand in for each
//! tool so every error is reached on purpose; one test builds the crate in `tests/fixtures/hello` for real.

use std::fs;
use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::Value;

const BIN: &str = env!("CARGO_BIN_EXE_rune-web-build");
const LOCK: &str =
    "version = 4\n\n[[package]]\nname = \"app\"\nversion = \"0.1.0\"\n\n[[package]]\nname = \"wasm-bindgen\"\nversion = \"0.2.129\"\n";

/// A scratch folder under `CARGO_TARGET_TMPDIR` with `bin/` for fake programs and `proj/` to run in.
struct Sandbox {
    root: PathBuf,
}

impl Sandbox {
    fn new(name: &str) -> Self {
        let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("cli").join(name);
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("bin")).expect("make bin");
        fs::create_dir_all(root.join("proj")).expect("make proj");
        fs::write(root.join("proj/Cargo.toml"), "[package]\nname = \"app\"\n").expect("write Cargo.toml");
        fs::write(root.join("proj/Cargo.lock"), LOCK).expect("write Cargo.lock");
        Self { root }
    }

    fn proj(&self) -> PathBuf {
        self.root.join("proj")
    }

    fn fake(&self, name: &str, script: &str) -> &Self {
        let path = self.root.join("bin").join(name);
        fs::write(&path, format!("#!/bin/sh\n{script}\n")).expect("write fake");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("chmod fake");
        self
    }

    /// A cargo that finds the manifest and, for `build`, runs `build`.
    fn cargo(&self, build: &str) -> &Self {
        self.fake("cargo", &format!("case \"$1\" in locate-project) printf '%s\\n' \"$PWD/Cargo.toml\" ;; build) {build} ;; esac"))
    }

    /// A cargo whose build writes a wasm file and reports it.
    fn good_cargo(&self) -> &Self {
        self.cargo(&artifact(APP, "cdylib", "app", "app.wasm"))
    }

    fn good_bindgen(&self) -> &Self {
        self.fake(
            "wasm-bindgen",
            "if [ \"$1\" = --version ]; then echo 'wasm-bindgen 0.2.129'; exit 0; fi
while [ $# -gt 1 ]; do case \"$1\" in --out-dir) dir=$2;; --out-name) name=$2;; esac; shift; done
cp \"$1\" \"$dir/${name}_bg.wasm\"; printf 'export {};\\n' > \"$dir/$name.js\"",
        )
    }

    /// Runs the tool in `proj/`. `PATH` is `bin/` alone, so a tool left out is a tool that is missing; the fakes
    /// use only the shell's builtins and `cp` and `head`, which `with_system` adds.
    fn run(&self, args: &[&str], with_system: bool) -> Output {
        let path = if with_system {
            format!("{}:/usr/bin:/bin", self.root.join("bin").display())
        } else {
            self.root.join("bin").display().to_string()
        };
        Command::new(BIN).args(args).current_dir(self.proj()).env("PATH", path).output().expect("run rune-web-build")
    }

    fn out_dir(&self) -> PathBuf {
        self.proj().join("web")
    }

    /// An earlier bundle of ours, as a build before this one would have left it.
    fn old_bundle(&self) {
        fs::create_dir_all(self.out_dir()).expect("make old bundle");
        fs::write(self.out_dir().join(".rune-web-build"), "old\n").expect("mark old bundle");
        fs::write(self.out_dir().join("app_bg.wasm"), "old").expect("write old module");
    }

    /// A cargo that reports `artifacts` (made with [`artifact`]) and writes each file it names.
    fn cargo_reporting(&self, artifacts: &[String]) -> &Self {
        self.cargo(&artifacts.join("; "))
    }

    fn nothing_left_behind(&self) {
        assert!(!self.out_dir().exists(), "no bundle may exist");
        assert!(!self.proj().join("web.partial").exists(), "no partial bundle may exist");
    }
}

/// A shell snippet for a fake cargo: writes `file` and reports a `compiler-artifact` message for it.
fn artifact(package_id: &str, kind: &str, name: &str, file: &str) -> String {
    format!(
        "head -c 300000 /dev/zero > \"$PWD/{file}\"; printf '%s\\n' '{{\"reason\":\"compiler-artifact\",\"package_id\":\"{package_id}\",\"target\":{{\"kind\":[\"{kind}\"],\"crate_types\":[\"{kind}\"],\"name\":\"{name}\"}},\"filenames\":[\"'\"$PWD\"'/{file}\"]}}'"
    )
}

const APP: &str = "path+file:///w/app#0.1.0";
const DEP: &str = "path+file:///w/dep#dep@0.3.0";

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[test]
fn prints_its_version() {
    let out = Command::new(BIN).arg("--version").output().expect("run rune-web-build");
    assert!(out.status.success());
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), concat!("rune-web-build ", env!("CARGO_PKG_VERSION")));
}

#[test]
fn doing_nothing_is_not_a_pass() {
    let out = Command::new(BIN).output().expect("run rune-web-build");
    assert_eq!(out.status.code(), Some(2));
    assert!(stderr(&out).contains("nothing was done"));
}

#[test]
fn no_manifest_is_exit_3() {
    let sb = Sandbox::new("no-manifest");
    sb.old_bundle();
    sb.fake("cargo", "echo 'could not find Cargo.toml' >&2; exit 101");
    let out = sb.run(&["build", "-p", "app", "--out", "web"], false);
    assert_eq!(out.status.code(), Some(3), "{}", stderr(&out));
    assert!(stderr(&out).contains("no Cargo.toml"));
    sb.nothing_left_behind();
}

#[test]
fn an_unreadable_lockfile_is_exit_3() {
    let sb = Sandbox::new("no-lock");
    sb.old_bundle();
    sb.good_cargo().good_bindgen();
    fs::remove_file(sb.proj().join("Cargo.lock")).expect("remove lock");
    let out = sb.run(&["build", "-p", "app", "--out", "web"], true);
    assert_eq!(out.status.code(), Some(3), "{}", stderr(&out));
    assert!(stderr(&out).contains("cannot read"));
    sb.nothing_left_behind();
}

#[test]
fn a_lockfile_without_wasm_bindgen_is_exit_4() {
    let sb = Sandbox::new("lock-without");
    sb.old_bundle();
    sb.good_cargo().good_bindgen();
    fs::write(sb.proj().join("Cargo.lock"), "version = 4\n\n[[package]]\nname = \"app\"\nversion = \"0.1.0\"\n").expect("write lock");
    let out = sb.run(&["build", "-p", "app", "--out", "web"], true);
    assert_eq!(out.status.code(), Some(4), "{}", stderr(&out));
    assert!(stderr(&out).contains("has no wasm-bindgen"));
    sb.nothing_left_behind();
}

#[test]
fn no_wasm_bindgen_on_path_is_exit_5_and_says_what_to_install() {
    let sb = Sandbox::new("bindgen-missing");
    sb.old_bundle();
    sb.good_cargo();
    let out = sb.run(&["build", "-p", "app", "--out", "web"], false);
    assert_eq!(out.status.code(), Some(5), "{}", stderr(&out));
    assert!(stderr(&out).contains("cargo install wasm-bindgen-cli --version 0.2.129 --locked"));
    sb.nothing_left_behind();
}

#[test]
fn another_wasm_bindgen_version_is_exit_6_and_cargo_never_runs() {
    let sb = Sandbox::new("bindgen-version");
    sb.old_bundle();
    sb.cargo("touch \"$PWD/cargo-ran\"").fake("wasm-bindgen", "echo 'wasm-bindgen 0.2.100'");
    let out = sb.run(&["build", "-p", "app", "--out", "web"], true);
    assert_eq!(out.status.code(), Some(6), "{}", stderr(&out));
    assert!(stderr(&out).contains("wasm-bindgen 0.2.100") && stderr(&out).contains("--version 0.2.129"));
    assert!(!sb.proj().join("cargo-ran").exists(), "a wrong wasm-bindgen must stop the build before cargo");
    sb.nothing_left_behind();
}

#[test]
fn a_failed_cargo_keeps_its_exit_code_and_removes_the_old_bundle() {
    let sb = Sandbox::new("cargo-fails");
    sb.cargo("echo 'error[E0425]: cannot find value' >&2; exit 101").good_bindgen();
    fs::create_dir_all(sb.out_dir()).expect("make old bundle");
    fs::write(sb.out_dir().join(".rune-web-build"), "old\n").expect("mark old bundle");
    fs::write(sb.out_dir().join("app_bg.wasm"), "old").expect("write old module");
    let out = sb.run(&["build", "-p", "app", "--out", "web"], true);
    assert_eq!(out.status.code(), Some(101), "{}", stderr(&out));
    assert!(stderr(&out).contains("error[E0425]"), "cargo's own output is shown");
    sb.nothing_left_behind();
}

#[test]
fn a_cargo_that_wrote_no_wasm_is_exit_8() {
    let sb = Sandbox::new("no-wasm");
    sb.cargo("printf '{\"reason\":\"compiler-artifact\",\"filenames\":[\"/t/libapp.rlib\"]}\\n'").good_bindgen();
    let out = sb.run(&["build", "-p", "app", "--out", "web"], true);
    assert_eq!(out.status.code(), Some(8), "{}", stderr(&out));
    assert!(stderr(&out).contains("reported no wasm file"));
    sb.nothing_left_behind();
}

#[test]
fn a_reported_wasm_that_is_not_there_is_exit_8() {
    let sb = Sandbox::new("gone-wasm");
    sb.old_bundle();
    sb.cargo(&format!("printf '%s\\n' '{{\"reason\":\"compiler-artifact\",\"package_id\":\"{APP}\",\"target\":{{\"kind\":[\"cdylib\"],\"name\":\"app\"}},\"filenames\":[\"/nowhere/app.wasm\"]}}'")).good_bindgen();
    let out = sb.run(&["build", "-p", "app", "--out", "web"], true);
    assert_eq!(out.status.code(), Some(8), "{}", stderr(&out));
    sb.nothing_left_behind();
}

#[test]
fn a_failing_wasm_bindgen_is_exit_9() {
    let sb = Sandbox::new("bindgen-fails");
    sb.good_cargo().fake(
        "wasm-bindgen",
        "if [ \"$1\" = --version ]; then echo 'wasm-bindgen 0.2.129'; exit 0; fi; echo 'bindgen: bad module' >&2; exit 1",
    );
    let out = sb.run(&["build", "-p", "app", "--out", "web"], true);
    assert_eq!(out.status.code(), Some(9), "{}", stderr(&out));
    sb.nothing_left_behind();
}

#[test]
fn a_wasm_bindgen_that_writes_no_module_is_exit_9() {
    let sb = Sandbox::new("bindgen-empty");
    sb.old_bundle();
    sb.good_cargo().fake("wasm-bindgen", "if [ \"$1\" = --version ]; then echo 'wasm-bindgen 0.2.129'; fi");
    let out = sb.run(&["build", "-p", "app", "--out", "web"], true);
    assert_eq!(out.status.code(), Some(9), "{}", stderr(&out));
    assert!(stderr(&out).contains("wrote no"));
    sb.nothing_left_behind();
}

#[test]
fn wasm_opt_asked_for_and_missing_is_exit_10() {
    let sb = Sandbox::new("opt-missing");
    sb.old_bundle();
    sb.good_cargo().good_bindgen();
    let out = sb.run(&["build", "-p", "app", "--out", "web", "--opt", "z"], true);
    assert_eq!(out.status.code(), Some(10), "{}", stderr(&out));
    assert!(stderr(&out).contains("version_126"));
    sb.nothing_left_behind();
}

#[test]
fn another_wasm_opt_release_is_exit_11() {
    let sb = Sandbox::new("opt-version");
    sb.old_bundle();
    sb.good_cargo().good_bindgen().fake("wasm-opt", "echo 'wasm-opt version 119 (version_119)'");
    let out = sb.run(&["build", "-p", "app", "--out", "web", "--opt", "z"], true);
    assert_eq!(out.status.code(), Some(11), "{}", stderr(&out));
    assert!(stderr(&out).contains("version 126"));
    sb.nothing_left_behind();
}

#[test]
fn a_failing_wasm_opt_is_exit_12() {
    let sb = Sandbox::new("opt-fails");
    sb.good_cargo().good_bindgen().fake(
        "wasm-opt",
        "if [ \"$1\" = --version ]; then echo 'wasm-opt version 126 (version_126)'; exit 0; fi; echo 'wasm-opt: invalid' >&2; exit 1",
    );
    let out = sb.run(&["build", "-p", "app", "--out", "web", "--opt", "z"], true);
    assert_eq!(out.status.code(), Some(12), "{}", stderr(&out));
    sb.nothing_left_behind();
}

#[test]
fn a_folder_the_tool_did_not_write_is_exit_14_and_kept() {
    let sb = Sandbox::new("foreign-out");
    sb.good_cargo().good_bindgen();
    fs::create_dir_all(sb.out_dir()).expect("make out");
    fs::write(sb.out_dir().join("mine.txt"), "keep").expect("write");
    let out = sb.run(&["build", "-p", "app", "--out", "web"], true);
    assert_eq!(out.status.code(), Some(14), "{}", stderr(&out));
    assert_eq!(fs::read_to_string(sb.out_dir().join("mine.txt")).expect("read"), "keep");
}

fn read_gz(path: &Path) -> Vec<u8> {
    let mut out = Vec::new();
    flate2::read::GzDecoder::new(fs::File::open(path).expect("open gz")).read_to_end(&mut out).expect("gunzip");
    out
}

fn read_br(path: &Path) -> Vec<u8> {
    let mut out = Vec::new();
    brotli::BrotliDecompress(&mut fs::File::open(path).expect("open br"), &mut out).expect("unbrotli");
    out
}

#[test]
fn a_build_writes_the_bundle_and_reports_each_step_and_each_file() {
    let sb = Sandbox::new("happy");
    sb.good_cargo().good_bindgen().fake(
        "wasm-opt",
        "if [ \"$1\" = --version ]; then echo 'wasm-opt version 126 (version_126)'; exit 0; fi
level=$1; while [ $# -gt 3 ]; do shift; done; echo \"$level\" > \"$PWD/opt-level\"; head -c 100000 \"$1\" > \"$3\"",
    );
    let out = sb.run(&["build", "-p", "app", "--out", "web", "--opt", "z", "--json"], true);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let report: Value = serde_json::from_slice(&out.stdout).expect("stdout is JSON");

    let steps: Vec<&str> = report["steps"].as_array().expect("steps").iter().map(|s| s["name"].as_str().expect("name")).collect();
    assert_eq!(steps, ["cargo", "wasm-bindgen", "wasm-opt", "compress"]);
    for step in report["steps"].as_array().expect("steps") {
        assert!(step["ran"].as_bool().expect("ran") && step["seconds"].is_f64(), "{step}");
    }
    assert_eq!(report["module_bytes_before_wasm_opt"], 300_000);
    assert_eq!(report["module_bytes_after_wasm_opt"], 100_000);
    assert_eq!(fs::read_to_string(sb.proj().join("opt-level")).expect("wasm-opt ran").trim(), "-Oz");

    let files = report["files"].as_array().expect("files");
    let module = files.iter().find(|f| f["path"] == "app_bg.wasm").expect("module in the report");
    assert_eq!(module["raw_bytes"], 100_000);
    let web = sb.out_dir();
    assert_eq!(module["gzip_bytes"], fs::metadata(web.join("app_bg.wasm.gz")).expect("gz").len());
    assert_eq!(module["brotli_bytes"], fs::metadata(web.join("app_bg.wasm.br")).expect("br").len());
    let original = fs::read(web.join("app_bg.wasm")).expect("module");
    assert_eq!(read_gz(&web.join("app_bg.wasm.gz")), original);
    assert_eq!(read_br(&web.join("app_bg.wasm.br")), original);
    assert!(web.join("app.js.gz").is_file() && web.join("app.js.br").is_file());
    assert!(!web.with_file_name("web.partial").exists());
}

#[test]
fn text_report_says_when_wasm_opt_did_not_run() {
    let sb = Sandbox::new("text");
    sb.good_cargo().good_bindgen();
    let out = sb.run(&["build", "-p", "app", "--out", "web"], true);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("wasm-opt") && text.contains("skipped") && text.contains("did not run"), "{text}");
    for step in ["cargo", "wasm-bindgen", "compress"] {
        assert!(text.contains(step), "{text}");
    }
    assert!(text.contains("app_bg.wasm") && text.contains("300,000"), "{text}");
}

/// The real thing: cargo builds `tests/fixtures/hello` for wasm32-unknown-unknown and the real wasm-bindgen of
/// its lockfile runs. It fails, not skips, where either is missing: CI installs both.
#[test]
fn builds_a_real_crate_for_the_browser() {
    let sb = Sandbox::new("real");
    sb.fake(
        "wasm-opt",
        "if [ \"$1\" = --version ]; then echo 'wasm-opt version 126 (version_126)'; exit 0; fi
level=$1; while [ $# -gt 3 ]; do shift; done; echo \"$level\" > \"$OPT_LOG\"; cp \"$1\" \"$3\"",
    );
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/hello");
    let path = format!("{}:{}", sb.root.join("bin").display(), std::env::var("PATH").expect("PATH"));
    let out_dir = sb.root.join("bundle");
    let out = Command::new(BIN)
        .args(["build", "-p", "hello", "--json", "--opt", "s", "--out"])
        .arg(&out_dir)
        .current_dir(&fixture)
        .env("PATH", path)
        .env("CARGO_TARGET_DIR", sb.root.join("target"))
        .env("OPT_LOG", sb.root.join("opt-level"))
        .output()
        .expect("run rune-web-build");
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert!(
        stderr(&out).contains("wasm32-unknown-unknown") || stderr(&out).contains("Finished"),
        "cargo's output is shown: {}",
        stderr(&out)
    );

    let module = fs::read(out_dir.join("hello_bg.wasm")).expect("module");
    assert_eq!(&module[..4], b"\0asm");
    assert!(out_dir.join("hello.js").is_file());
    assert_eq!(read_br(&out_dir.join("hello_bg.wasm.br")), module);
    assert_eq!(read_gz(&out_dir.join("hello_bg.wasm.gz")), module);
    assert_eq!(fs::read_to_string(sb.root.join("opt-level")).expect("wasm-opt ran").trim(), "-Os");

    let report: Value = serde_json::from_slice(&out.stdout).expect("stdout is JSON");
    assert_eq!(report["wasm_bindgen"], "0.2.129");
    assert_eq!(report["profile"], "release");
}

// Rule: the module is the artifact of the package and target that were asked for, never one of a dependency.

fn bundle_modules(sb: &Sandbox) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(sb.out_dir())
        .expect("read bundle")
        .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with("_bg.wasm"))
        .collect();
    names.sort();
    names
}

#[test]
fn a_dependency_that_is_a_cdylib_is_not_the_apps_module() {
    let sb = Sandbox::new("dep-only");
    sb.cargo_reporting(&[artifact(DEP, "cdylib", "dep", "dep.wasm"), artifact(APP, "lib", "app", "libapp.rlib")]).good_bindgen();
    sb.old_bundle();
    let out = sb.run(&["build", "-p", "app", "--out", "web"], true);
    assert_eq!(out.status.code(), Some(8), "{}", stderr(&out));
    assert!(stderr(&out).contains("reported no wasm file of its own"), "{}", stderr(&out));
    sb.nothing_left_behind();
}

#[test]
fn a_cdylib_app_with_a_cdylib_dependency_builds_the_apps_module() {
    let sb = Sandbox::new("app-and-dep");
    sb.cargo_reporting(&[artifact(DEP, "cdylib", "dep", "dep.wasm"), artifact(APP, "cdylib", "app", "app.wasm")]).good_bindgen();
    let out = sb.run(&["build", "-p", "app", "--out", "web"], true);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(bundle_modules(&sb), ["app_bg.wasm"]);
}

#[test]
fn a_package_whose_name_starts_like_another_is_not_it() {
    let sb = Sandbox::new("prefix-name");
    sb.cargo_reporting(&[artifact("path+file:///w/app-extra#0.1.0", "cdylib", "app_extra", "app_extra.wasm")]).good_bindgen();
    let out = sb.run(&["build", "-p", "app", "--out", "web"], true);
    assert_eq!(out.status.code(), Some(8), "{}", stderr(&out));
}

#[test]
fn a_binary_builds_beside_a_cdylib_library_of_the_same_package() {
    let sb = Sandbox::new("bin-and-lib");
    sb.cargo_reporting(&[
        artifact(APP, "cdylib", "app", "app.wasm"),
        artifact(APP, "bin", "tool", "tool.wasm"),
        artifact(DEP, "bin", "tool", "deptool.wasm"),
        artifact(APP, "bin", "other", "other.wasm"),
    ])
    .good_bindgen();
    let out = sb.run(&["build", "-p", "app", "--bin", "tool", "--out", "web"], true);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(bundle_modules(&sb), ["tool_bg.wasm"]);
}

#[test]
fn a_library_build_ignores_the_packages_binaries() {
    let sb = Sandbox::new("lib-and-bin");
    sb.cargo_reporting(&[artifact(APP, "bin", "tool", "tool.wasm"), artifact(APP, "cdylib", "app", "app.wasm")]).good_bindgen();
    let out = sb.run(&["build", "-p", "app", "--out", "web"], true);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(bundle_modules(&sb), ["app_bg.wasm"]);
}

#[test]
fn an_old_style_package_id_is_read_too() {
    let sb = Sandbox::new("old-id");
    sb.cargo_reporting(&[artifact("app 0.1.0 (path+file:///w/app)", "cdylib", "app", "app.wasm")]).good_bindgen();
    let out = sb.run(&["build", "-p", "app", "--out", "web"], true);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
}

// Rule: `--name` is one plain file name, and the module is among the files that were compressed.

#[test]
fn a_name_that_is_not_one_plain_file_name_is_refused_before_anything_is_touched() {
    for bad in ["../../x", "a/b", "a\\b", ".hidden", "-x", ""] {
        let sb = Sandbox::new("bad-name");
        sb.good_cargo().good_bindgen();
        sb.old_bundle();
        let out = sb.run(&["build", "-p", "app", "--out", "web", &format!("--name={bad}")], true);
        assert_eq!(out.status.code(), Some(2), "name {bad:?}: {}", stderr(&out));
        assert!(stderr(&out).contains("--name"), "name {bad:?}: {}", stderr(&out));
        assert!(sb.out_dir().join("app_bg.wasm").is_file(), "usage errors leave the earlier bundle alone");
        assert!(!sb.root.join("x_bg.wasm").exists() && !sb.root.join("proj/x_bg.wasm").exists());
    }
}

#[test]
fn a_module_that_is_not_in_the_compressed_files_is_exit_9() {
    let sb = Sandbox::new("module-link");
    sb.good_cargo().fake(
        "wasm-bindgen",
        "if [ \"$1\" = --version ]; then echo 'wasm-bindgen 0.2.129'; exit 0; fi
while [ $# -gt 1 ]; do case \"$1\" in --out-dir) dir=$2;; --out-name) name=$2;; esac; shift; done
ln -s \"$1\" \"$dir/${name}_bg.wasm\"; printf 'export {};\\n' > \"$dir/$name.js\"",
    );
    sb.old_bundle();
    let out = sb.run(&["build", "-p", "app", "--out", "web"], true);
    assert_eq!(out.status.code(), Some(9), "{}", stderr(&out));
    sb.nothing_left_behind();
}

// Rule: one build at a time writes to one `--out`.

#[test]
fn a_second_build_to_the_same_out_is_exit_15_and_the_first_finishes() {
    let sb = Sandbox::new("two-builds");
    // The first build's cargo says it is running through one named pipe and waits on another to go on.
    sb.cargo(&format!("echo up > \"$PWD/started\"; read go < \"$PWD/release\"; {}", artifact(APP, "cdylib", "app", "app.wasm")))
        .good_bindgen();
    for pipe in ["started", "release"] {
        let made = Command::new("mkfifo").arg(sb.proj().join(pipe)).status().expect("run mkfifo");
        assert!(made.success(), "mkfifo {pipe}");
    }
    let path = format!("{}:/usr/bin:/bin", sb.root.join("bin").display());
    let mut first = Command::new(BIN)
        .args(["build", "-p", "app", "--out", "web"])
        .current_dir(sb.proj())
        .env("PATH", &path)
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("start the first build");
    fs::read_to_string(sb.proj().join("started")).expect("wait for the first build's cargo");
    assert!(sb.proj().join("web.partial").exists(), "the first build holds the folder");
    let second = sb.run(&["build", "-p", "app", "--out", "web"], true);
    assert_eq!(second.status.code(), Some(15), "{}", stderr(&second));
    assert!(stderr(&second).contains("another build"), "{}", stderr(&second));
    fs::write(sb.proj().join("release"), "go\n").expect("let the first build go on");
    assert!(first.wait().expect("wait").success(), "the first build must finish");
    assert_eq!(bundle_modules(&sb), ["app_bg.wasm"]);
    assert!(sb.out_dir().join("app_bg.wasm.br").is_file());
}

#[test]
fn builds_to_different_folders_do_not_wait_for_each_other() {
    let sb = Sandbox::new("two-folders");
    sb.good_cargo().good_bindgen();
    assert_eq!(sb.run(&["build", "-p", "app", "--out", "one"], true).status.code(), Some(0));
    assert_eq!(sb.run(&["build", "-p", "app", "--out", "two"], true).status.code(), Some(0));
}

#[test]
fn help_does_not_say_the_tool_downloads_nothing() {
    let out = Command::new(BIN).args(["build", "--help"]).output().expect("run");
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(!text.contains("downloads nothing"), "cargo may fetch crates: {text}");
    assert!(text.contains("never downloads wasm-bindgen"), "{text}");
}
