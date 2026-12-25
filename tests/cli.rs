//! Runs the built binary the way CI does. Fake `cargo`, `wasm-bindgen` and `wasm-opt` programs stand in for each
//! tool so every error is reached on purpose; one test builds the crate in `tests/fixtures/hello` for real.

use std::fs;
use std::io::Read;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use serde_json::Value;

const BIN: &str = env!("CARGO_BIN_EXE_rune-web-build");
const LOCK: &str =
    "version = 4\n\n[[package]]\nname = \"app\"\nversion = \"0.1.0\"\n\n[[package]]\nname = \"wasm-bindgen\"\nversion = \"0.2.129\"\n";

/// How the marker file of a bundle this tool wrote starts.
const MARK: &str = "rune-web-build 0.1.0\n";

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
        fs::write(self.out_dir().join(".rune-web-build"), MARK).expect("mark old bundle");
        fs::write(self.out_dir().join("app_bg.wasm"), "old").expect("write old module");
    }

    /// A cargo that reports `artifacts` (made with [`artifact`]) and writes each file it names.
    fn cargo_reporting(&self, artifacts: &[String]) -> &Self {
        self.cargo(&artifacts.join("; "))
    }

    /// Where a build to [`Self::out_dir`] works.
    fn partial(&self) -> PathBuf {
        self.proj().join("web.partial")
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
    fs::write(sb.out_dir().join(".rune-web-build"), MARK).expect("mark old bundle");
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

/// A budget with one limit for the module [`Sandbox::good_cargo`] makes, 300,000 bytes raw.
fn budget(sb: &Sandbox, file: &str, raw: u64) {
    let text = format!(r#"{{"files":[{{"path":"{file}","raw_bytes":{raw},"gzip_bytes":300000,"brotli_bytes":300000}}]}}"#);
    fs::write(sb.proj().join("budget.json"), text).expect("write budget");
}

#[test]
fn a_bundle_within_its_budget_passes_and_the_report_says_what_has_no_limit() {
    let sb = Sandbox::new("budget-within");
    sb.good_cargo().good_bindgen();
    budget(&sb, "app_bg.wasm", 300_000);
    let out = sb.run(&["build", "-p", "app", "--out", "web", "--budget", "budget.json"], true);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("budget: 1 file within the limits in budget.json\nno limit for app.js\n"), "{text}");
    assert!(sb.out_dir().join("app_bg.wasm").is_file());

    let out = sb.run(&["build", "-p", "app", "--out", "web", "--budget", "budget.json", "--json"], true);
    let report: Value = serde_json::from_slice(&out.stdout).expect("stdout is JSON");
    assert_eq!(report["budget"], serde_json::json!({ "file": "budget.json", "files_checked": 1, "files_without_limit": ["app.js"] }));

    let out = sb.run(&["build", "-p", "app", "--out", "web"], true);
    assert!(String::from_utf8_lossy(&out.stdout).contains("budget: not checked"), "no budget must not read as a passed one");
}

#[test]
fn a_file_over_its_budget_is_exit_16_and_names_the_growth() {
    let sb = Sandbox::new("budget-over");
    sb.old_bundle();
    sb.good_cargo().good_bindgen();
    budget(&sb, "app_bg.wasm", 298_766);
    let out = sb.run(&["build", "-p", "app", "--out", "web", "--budget", "budget.json"], true);
    assert_eq!(out.status.code(), Some(16), "{}", stderr(&out));
    assert!(stderr(&out).contains("app_bg.wasm: raw 300,000 B, limit 298,766 B, 1,234 B over"), "{}", stderr(&out));
    assert!(out.stdout.is_empty(), "no report of a build that failed");
    sb.nothing_left_behind();
}

#[test]
fn a_budget_that_cannot_be_used_is_exit_17_and_cargo_never_runs() {
    for text in [None, Some("{\"files\":[]}"), Some("not json")] {
        let sb = Sandbox::new("budget-bad");
        sb.old_bundle();
        sb.cargo("touch \"$PWD/cargo-ran\"").good_bindgen();
        if let Some(text) = text {
            fs::write(sb.proj().join("budget.json"), text).expect("write budget");
        }
        let out = sb.run(&["build", "-p", "app", "--out", "web", "--budget", "budget.json"], true);
        assert_eq!(out.status.code(), Some(17), "{text:?}: {}", stderr(&out));
        assert!(stderr(&out).contains("cannot use the budget budget.json"), "{text:?}: {}", stderr(&out));
        assert!(!sb.proj().join("cargo-ran").exists(), "{text:?}");
        sb.nothing_left_behind();
    }
}

#[test]
fn a_budget_for_a_file_the_bundle_does_not_have_is_exit_17() {
    let sb = Sandbox::new("budget-missing");
    sb.good_cargo().good_bindgen();
    budget(&sb, "renamed_bg.wasm", 300_000);
    let out = sb.run(&["build", "-p", "app", "--out", "web", "--budget", "budget.json"], true);
    assert_eq!(out.status.code(), Some(17), "{}", stderr(&out));
    assert!(stderr(&out).contains("renamed_bg.wasm: has a limit, but is not"), "{}", stderr(&out));
    sb.nothing_left_behind();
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
        .args(["build", "-p", "hello", "--json", "--opt", "s", "--budget", "budget.json", "--out"])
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
    assert_eq!(report["budget"]["files_checked"], 2, "the fixture's checked-in budget");
}

/// The real `wasm-opt` too, with the flags the tool gives it, on a module that uses what those flags allow. It
/// fails, not skips, without binaryen `version_126` on `PATH`: CI installs it.
#[test]
fn the_real_wasm_opt_shrinks_a_real_module() {
    let sb = Sandbox::new("real-opt");
    let build = |args: &[&str], out_dir: &Path| {
        let out = Command::new(BIN)
            .args(["build", "-p", "hello@0.1.0", "--json", "--out"])
            .arg(out_dir)
            .args(args)
            .current_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/hello"))
            .env("CARGO_TARGET_DIR", sb.root.join("target"))
            .output()
            .expect("run rune-web-build");
        assert_eq!(out.status.code(), Some(0), "{args:?}: {}", stderr(&out));
        let report: Value = serde_json::from_slice(&out.stdout).expect("stdout is JSON");
        let module = fs::read(out_dir.join("hello_bg.wasm")).expect("module");
        assert_eq!(&module[..4], b"\0asm");
        assert_eq!(report["module_bytes_after_wasm_opt"], module.len());
        let before = report["module_bytes_before_wasm_opt"].as_u64().expect("size before");
        assert!((module.len() as u64) < before, "{args:?}: {} bytes, {before} before", module.len());
        // An engine's own judgment: wasm-opt rewrote the module, so its word is not enough.
        let valid = Command::new("node")
            .args(["-e", "process.exit(WebAssembly.validate(require('fs').readFileSync(process.argv[1])) ? 0 : 1)"])
            .arg(out_dir.join("hello_bg.wasm"))
            .status()
            .expect("run node");
        assert!(valid.success(), "{args:?}: not a valid module");
        // The custom section with the function names: the length of its name, then its name.
        module.windows(5).any(|w| w == b"\x04name")
    };
    assert!(!build(&["--opt", "z"], &sb.root.join("plain")), "no names unless asked for");
    assert!(build(&["--opt", "3", "--names"], &sb.root.join("named")), "--names keeps them through wasm-opt");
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

#[test]
fn a_package_can_be_named_the_ways_cargo_allows() {
    const IN_FOLDER: &str = "path+file:///w/folder#app@0.1.0";
    let cases = [
        ("app@0.1.0", APP, 0),
        ("app@0.1", APP, 0),
        ("app:0.1.0", APP, 0),
        ("app@0.1.0", IN_FOLDER, 0),
        ("app@0.1.0", "app 0.1.0 (path+file:///w/app)", 0),
        ("path+file:///w/app#0.1.0", APP, 0),
        ("file:///w/app", APP, 0),
        (IN_FOLDER, IN_FOLDER, 0),
        // Another version of the same name is another package.
        ("app@0.1.0", "registry+https://host/index#app@0.1.1", 8),
        ("app@0.1", "registry+https://host/index#app@0.10.0", 8),
    ];
    for (asked, reported, code) in cases {
        let sb = Sandbox::new("package-spec");
        sb.cargo_reporting(&[artifact(reported, "cdylib", "app", "app.wasm")]).good_bindgen();
        let out = sb.run(&["build", "-p", asked, "--out", "web"], true);
        assert_eq!(out.status.code(), Some(code), "-p {asked} for {reported}: {}", stderr(&out));
    }
}

#[test]
fn a_package_pattern_is_exit_2() {
    let sb = Sandbox::new("package-pattern");
    sb.good_cargo().good_bindgen();
    let out = sb.run(&["build", "-p", "ap*", "--out", "web"], true);
    assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
    assert!(stderr(&out).contains("one package"), "{}", stderr(&out));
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

// Rule: one build at a time writes to one `--out`, and a killed one is not in the way of the next.

/// A build that stops in the program it is told to, until it is let go. It says it got there through one named
/// pipe and waits on another, so no test waits on time.
struct Held {
    build: std::process::Child,
    release: PathBuf,
}

/// Goes in front of what the fake program `at` does: there a build started with [`Held::start`]`(_, at)` stops.
fn hold(at: &str) -> String {
    format!("if [ \"$HOLD\" = {at} ]; then echo up > \"$PWD/{at}.started\"; read go < \"$PWD/{at}.release\"; fi")
}

impl Held {
    fn start(sb: &Sandbox, at: &str) -> Self {
        let [started, release] = ["started", "release"].map(|pipe| sb.proj().join(format!("{at}.{pipe}")));
        let made = Command::new("mkfifo").args([&started, &release]).status().expect("run mkfifo");
        assert!(made.success(), "mkfifo for {at}");
        let build = Command::new(BIN)
            .args(["build", "-p", "app", "--out", "web"])
            .current_dir(sb.proj())
            .env("PATH", format!("{}:/usr/bin:/bin", sb.root.join("bin").display()))
            .env("HOLD", at)
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .expect("start the build");
        fs::read_to_string(started).expect("wait until the build is there");
        Self { build, release }
    }

    /// Kills the build itself. The program it was running goes on, as it does after a real `kill -9`.
    fn kill(&mut self) {
        self.build.kill().expect("kill the build");
        self.build.wait().expect("wait for the killed build");
    }

    /// Lets the held program go on and waits until it and the build have ended: both hold the other end of stderr.
    /// Returns the build's exit code and what was said.
    fn finish(mut self) -> (Option<i32>, String) {
        fs::write(&self.release, "go\n").expect("let it go on");
        let mut said = String::new();
        self.build.stderr.take().expect("stderr").read_to_string(&mut said).expect("read stderr");
        (self.build.wait().expect("wait").code(), said)
    }
}

fn held_cargo(sb: &Sandbox) {
    sb.cargo(&format!("{}; {}", hold("cargo"), artifact(APP, "cdylib", "app", "app.wasm"))).good_bindgen();
}

#[test]
fn a_second_build_to_the_same_out_is_exit_15_and_the_first_finishes() {
    let sb = Sandbox::new("two-builds");
    held_cargo(&sb);
    symlink("proj", sb.root.join("link")).expect("link the parent folder");
    let first = Held::start(&sb, "cargo");
    let absolute = sb.out_dir().display().to_string();
    for same in ["web", "./web/", "web/.", "../proj/web", "../link/web", &absolute] {
        let second = sb.run(&["build", "-p", "app", "--out", same], true);
        assert_eq!(second.status.code(), Some(15), "{same}: {}", stderr(&second));
        assert!(stderr(&second).contains("another build"), "{same}: {}", stderr(&second));
    }
    let other = sb.run(&["build", "-p", "app", "--out", "other"], true);
    assert_eq!(other.status.code(), Some(0), "another folder beside it is free: {}", stderr(&other));
    assert_eq!(first.finish().0, Some(0), "the first build must finish");
    assert_eq!(bundle_modules(&sb), ["app_bg.wasm"]);
    assert!(sb.out_dir().join("app_bg.wasm.br").is_file());
}

#[test]
fn a_build_killed_in_cargo_does_not_block_the_next_one() {
    let sb = Sandbox::new("killed-in-cargo");
    held_cargo(&sb);
    let mut first = Held::start(&sb, "cargo");
    first.kill();
    let next = sb.run(&["build", "-p", "app", "--out", "web"], true);
    assert_eq!(next.status.code(), Some(0), "{}", stderr(&next));
    assert_eq!(bundle_modules(&sb), ["app_bg.wasm"]);
    first.finish();
    assert_eq!(beside(&sb), ["web"]);
}

#[test]
fn a_wasm_bindgen_that_outlives_its_killed_build_keeps_the_folder_until_it_ends() {
    let sb = Sandbox::new("killed-in-bindgen");
    sb.good_cargo().good_bindgen();
    let path = sb.root.join("bin/wasm-bindgen");
    let script = fs::read_to_string(&path).expect("read the fake");
    fs::write(&path, script.replace("while [", &format!("{}\nwhile [", hold("wasm-bindgen")))).expect("write the fake");
    let mut first = Held::start(&sb, "wasm-bindgen");
    first.kill();
    let during = sb.run(&["build", "-p", "app", "--out", "web"], true);
    assert_eq!(during.status.code(), Some(15), "it still writes there: {}", stderr(&during));
    first.finish();
    let after = sb.run(&["build", "-p", "app", "--out", "web"], true);
    assert_eq!(after.status.code(), Some(0), "{}", stderr(&after));
    assert_eq!(beside(&sb), ["web"]);
}

#[test]
fn what_a_killed_build_can_leave_is_cleared_by_the_next_one() {
    type Leave = fn(&Path);
    let left: [(&str, Leave); 4] = [
        ("a folder with nothing in it", |_| {}),
        ("a sign with nothing in it", |p| fs::write(p.join(SIGN), "").expect("write")),
        ("half a bundle", |p| {
            fs::write(p.join(SIGN), "rune-web-build 0.1.0 is building here\n").expect("write");
            fs::write(p.join(".rune-web-build"), MARK).expect("write");
            fs::create_dir(p.join("snippets")).expect("make a folder");
            fs::write(p.join("snippets/a.js"), "half").expect("write");
        }),
        ("another version's folder", |p| {
            fs::write(p.join(SIGN), "rune-web-build 0.0.9 is building here\n").expect("write");
        }),
    ];
    for (what, leave) in left {
        let sb = Sandbox::new("killed-leftovers");
        sb.good_cargo().good_bindgen();
        sb.old_bundle();
        fs::create_dir(sb.partial()).expect("make the working folder");
        leave(&sb.partial());
        let out = sb.run(&["build", "-p", "app", "--out", "web"], true);
        assert_eq!(out.status.code(), Some(0), "{what}: {}", stderr(&out));
        assert!(!sb.out_dir().join("snippets").exists(), "{what}: nothing of it is in the bundle");
        assert_eq!(beside(&sb), ["web"], "{what}");
    }
}

// Rule: a build touches `<out>.partial` only while that is the very folder it has locked.

/// A folder of somebody else, for a fake program to put where the build works.
fn their_docs(sb: &Sandbox) -> PathBuf {
    let docs = sb.root.join("docs");
    fs::create_dir_all(docs.join("sub")).expect("make docs");
    for file in ["mine", "app.js", "sub/mine2"] {
        fs::write(docs.join(file), "theirs").expect("write");
    }
    docs
}

/// Puts `swap` (shell, run in `proj/`) into the fake program `at`, then lets that program do `after`.
fn swapping(sb: &Sandbox, at: &str, swap: &str, after: &str) {
    let app = artifact(APP, "cdylib", "app", "app.wasm");
    sb.cargo(&if at == "cargo" { format!("{swap}; {app}; {after}") } else { app }).good_bindgen();
    sb.fake(
        "wasm-opt",
        &format!(
            "if [ \"$1\" = --version ]; then echo 'wasm-opt version 126 (version_126)'; exit 0; fi
while [ $# -gt 3 ]; do shift; done; cp \"$1\" \"$3\"; {}",
            if at == "wasm-opt" { format!("{swap}; {after}") } else { String::new() }
        ),
    );
    if at == "wasm-bindgen" {
        let path = sb.root.join("bin/wasm-bindgen");
        let script = fs::read_to_string(&path).expect("read the fake");
        fs::write(&path, format!("{script}{swap}; {after}\n")).expect("write the fake");
    }
}

#[test]
fn what_is_put_in_the_place_of_the_working_folder_is_never_touched() {
    // What the swap leaves at `web.partial`, and where what must stay as it is can be found after it.
    let swaps = [
        ("a link", "mv web.partial gone; ln -s ../docs web.partial", "docs"),
        ("a folder", "mv web.partial gone; mv ../docs web.partial", "proj/web.partial"),
        (
            "a folder with a sign that says it is ours",
            "cp web.partial/.rune* ../docs; mv web.partial gone; mv ../docs web.partial",
            "proj/web.partial",
        ),
        ("a link to the folder itself", "mv web.partial gone; ln -s gone web.partial", "proj/gone"),
    ];
    for at in ["cargo", "wasm-bindgen", "wasm-opt"] {
        for (what, swap, kept) in swaps {
            for (after, code) in [("exit 0", 14), ("exit 1", if at == "cargo" { 1 } else { 14 })] {
                let case = format!("{what}, in {at}, then {after}");
                let sb = Sandbox::new("swapped");
                their_docs(&sb);
                // What is there right after the swap, in the same words as below.
                let seen = "ls -laRi web.partial/ | grep -v '\\.\\.$' > seen";
                swapping(&sb, at, &format!("{swap}; {seen}"), after);
                let out = sb.run(&["build", "-p", "app", "--out", "web", "--opt", "z"], true);
                assert_eq!(out.status.code(), Some(code), "{case}: {}", stderr(&out));
                assert!(stderr(&out).contains("web.partial was moved, removed or replaced"), "{case}: {}", stderr(&out));
                let now = Command::new("/bin/sh")
                    .args(["-c", "ls -laRi web.partial/ | grep -v '\\.\\.$'"])
                    .current_dir(sb.proj())
                    .output()
                    .expect("list the folder");
                assert_eq!(String::from_utf8_lossy(&now.stdout), fs::read_to_string(sb.proj().join("seen")).expect("seen"), "{case}");
                if what != "a link to the folder itself" {
                    for file in ["mine", "app.js", "sub/mine2"] {
                        assert_eq!(fs::read_to_string(sb.root.join(kept).join(file)).expect("theirs"), "theirs", "{case}: {file}");
                    }
                }
                assert!(!sb.out_dir().exists(), "{case}: no bundle");
            }
        }
    }
}

#[test]
fn a_build_whose_folder_was_removed_leaves_the_folder_of_the_next_build_alone() {
    for (removed, remove) in [("the folder", "rm -rf web.partial"), ("all that is in it", "rm web.partial/.rune*")] {
        for (then, code) in [("", 14), ("if [ \"$HOLD\" = cargo ]; then exit 1; fi", 1)] {
            let case = format!("{removed} removed, then cargo exits: {then:?}");
            let sb = Sandbox::new("removed-during-build");
            sb.cargo(&format!("{}; {}; {then}", hold("cargo"), artifact(APP, "cdylib", "app", "app.wasm"))).good_bindgen();
            let path = sb.root.join("bin/wasm-bindgen");
            let script = fs::read_to_string(&path).expect("read the fake");
            fs::write(&path, format!("{script}\nprintf half > \"$dir/half.js\"; {}\n", hold("wasm-bindgen"))).expect("write the fake");

            let first = Held::start(&sb, "cargo");
            let gone = Command::new("/bin/sh").args(["-c", remove]).current_dir(sb.proj()).status().expect("remove");
            assert!(gone.success(), "{case}");
            let second = Held::start(&sb, "wasm-bindgen");
            let half = describe(&sb.partial());

            let (ended, said) = first.finish();
            assert_eq!(ended, Some(code), "{case}: {said}");
            assert!(said.contains("web.partial was moved, removed or replaced"), "{case}: {said}");
            assert_eq!(describe(&sb.partial()), half, "{case}: the second build's folder is as it was");
            assert!(!sb.out_dir().exists(), "{case}: half a bundle must not be published");

            let (ended, said) = second.finish();
            assert_eq!(ended, Some(0), "{case}: {said}");
            assert_eq!(bundle_modules(&sb), ["app_bg.wasm"], "{case}");
            assert!(sb.out_dir().join("half.js.br").is_file(), "{case}: it is the second build's bundle, whole");
            assert_eq!(beside(&sb), ["web"], "{case}");
        }
    }
}

#[test]
fn a_working_folder_removed_during_compression_is_exit_14() {
    let sb = Sandbox::new("removed-in-compression");
    // Random bytes keep Brotli busy for long after its output file is there, which is what the remover waits for. It
    // lets go of the lock and of the build's output, so nothing waits for it.
    sb.cargo(&artifact(APP, "cdylib", "app", "app.wasm").replace("head -c 300000 /dev/zero", "head -c 600000 /dev/urandom")).good_bindgen();
    let path = sb.root.join("bin/wasm-bindgen");
    let script = fs::read_to_string(&path).expect("read the fake");
    let remover = "(while [ -d web.partial ] && ! [ -e web.partial/app_bg.wasm.br ]; do :; done
while [ -d web.partial ]; do rm -rf web.partial; done) </dev/null >/dev/null 2>&1 &";
    fs::write(&path, format!("{script}\n{remover}\n")).expect("write the fake");
    let out = sb.run(&["build", "-p", "app", "--out", "web"], true);
    assert_eq!(out.status.code(), Some(14), "{}", stderr(&out));
    assert!(stderr(&out).contains("web.partial was moved, removed or replaced"), "{}", stderr(&out));
    sb.nothing_left_behind();
}

// Rule: beside `--out` the tool uses one path, the folder `<out>.partial`, and only when that is its own.

/// The file that says a build works in a folder; it holds the lock.
const SIGN: &str = ".rune-web-build.building";

/// What is in `proj/` with a name that starts with `web`.
fn beside(sb: &Sandbox) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(sb.proj())
        .expect("read proj")
        .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with("web"))
        .collect();
    names.sort();
    names
}

/// Everything about a path that a build could change: what it is, its permissions, inode and content.
fn describe(path: &Path) -> String {
    let meta = fs::symlink_metadata(path).unwrap_or_else(|e| panic!("{} is gone: {e}", path.display()));
    let mode = meta.permissions().mode() & 0o777;
    let head = format!("{} {mode:o} {}", path.display(), meta.ino());
    if meta.is_symlink() {
        return format!("{head} -> {}", fs::read_link(path).expect("read link").display());
    }
    if meta.is_dir() {
        let mut inside: Vec<PathBuf> = fs::read_dir(path).expect("read folder").map(|e| e.expect("entry").path()).collect();
        inside.sort();
        return format!("{head} [{}]", inside.iter().map(|p| describe(p)).collect::<Vec<_>>().join(", "));
    }
    let chmod = |to: u32| fs::set_permissions(path, fs::Permissions::from_mode(to)).expect("chmod");
    chmod(0o600);
    let content = fs::read(path).expect("read file");
    chmod(mode);
    format!("{head} {:?}", String::from_utf8_lossy(&content))
}

/// For each kind of thing somebody could have at `proj/<name>`: makes a sandbox with `setup`, puts the thing
/// there, runs `check` and expects the thing, and what a link points to, to be as it was.
fn each_foreign_thing(sandbox: &str, name: &str, setup: &dyn Fn(&Sandbox), check: &dyn Fn(&str, &Sandbox)) {
    let kinds = ["file", "empty file", "unreadable file", "held file", "link to a file", "link to a folder", "dangling link", "folder"];
    for kind in kinds {
        let sb = Sandbox::new(sandbox);
        sb.good_cargo().good_bindgen();
        setup(&sb);
        let at = sb.proj().join(name);
        let elsewhere = sb.root.join("elsewhere");
        let mut held = None;
        match kind {
            "empty file" => fs::write(&at, "").expect("write"),
            "link to a file" => {
                fs::write(&elsewhere, "theirs").expect("write");
                symlink(&elsewhere, &at).expect("link");
            }
            "link to a folder" => {
                fs::create_dir(&elsewhere).expect("make a folder");
                fs::write(elsewhere.join("notes.txt"), "theirs").expect("write");
                symlink(&elsewhere, &at).expect("link");
            }
            "dangling link" => symlink(&elsewhere, &at).expect("link"),
            "folder" => {
                fs::create_dir(&at).expect("make a folder");
                fs::write(at.join("notes.txt"), "theirs").expect("write");
            }
            _ => fs::write(&at, "theirs").expect("write"),
        }
        if kind == "unreadable file" {
            fs::set_permissions(&at, fs::Permissions::from_mode(0o000)).expect("chmod");
        }
        if kind == "held file" {
            let file = fs::File::open(&at).expect("open");
            file.lock().expect("lock");
            held = Some(file);
        }
        let target = || if elsewhere.exists() { describe(&elsewhere) } else { "nothing".to_string() };
        let before = (describe(&at), target());
        check(kind, &sb);
        assert_eq!((describe(&at), target()), before, "{kind}: it must be as it was");
        drop(held);
    }
}

#[test]
fn a_lock_file_of_somebody_else_beside_the_bundle_is_never_touched() {
    each_foreign_thing("foreign-lock", "web.lock", &|_| {}, &|kind, sb| {
        let out = sb.run(&["build", "-p", "app", "--out", "web"], true);
        assert_eq!(out.status.code(), Some(0), "{kind}: {}", stderr(&out));
        assert_eq!(beside(sb), ["web", "web.lock"], "{kind}");
        assert!(!sb.out_dir().join(SIGN).exists(), "{kind}: a finished bundle has no sign of a build");
    });
}

#[test]
fn something_else_where_the_tool_works_is_exit_14_and_says_the_earlier_bundle_is_still_there() {
    each_foreign_thing("foreign-partial", "web.partial", &Sandbox::old_bundle, &|kind, sb| {
        let old = describe(&sb.out_dir());
        let out = sb.run(&["build", "-p", "app", "--out", "web"], true);
        assert_eq!(out.status.code(), Some(14), "{kind}: {}", stderr(&out));
        assert!(stderr(&out).contains("web.partial") && stderr(&out).contains("earlier bundle"), "{kind}: {}", stderr(&out));
        assert_eq!(describe(&sb.out_dir()), old, "{kind}: the earlier bundle is as it was");
    });
}

#[test]
fn something_else_at_the_output_itself_is_exit_14_and_kept() {
    each_foreign_thing("foreign-out-kinds", "web", &|_| {}, &|kind, sb| {
        let out = sb.run(&["build", "-p", "app", "--out", "web"], true);
        assert_eq!(out.status.code(), Some(14), "{kind}: {}", stderr(&out));
        assert_eq!(beside(sb), ["web"], "{kind}");
    });
}

#[test]
fn a_foreign_output_folder_leaves_the_working_folder_as_it_was_too() {
    for left in ["nothing", SIGN] {
        let sb = Sandbox::new("foreign-out-and-partial");
        sb.good_cargo().good_bindgen();
        for folder in [sb.out_dir(), sb.partial()] {
            fs::create_dir(folder).expect("make a folder");
        }
        fs::write(sb.out_dir().join("notes.txt"), "theirs").expect("write");
        if left == SIGN {
            fs::write(sb.partial().join(SIGN), "rune-web-build 0.1.0 is building here\n").expect("write");
        }
        let before = (describe(&sb.out_dir()), describe(&sb.partial()));
        let out = sb.run(&["build", "-p", "app", "--out", "web"], true);
        assert_eq!(out.status.code(), Some(14), "{left}: {}", stderr(&out));
        assert_eq!((describe(&sb.out_dir()), describe(&sb.partial())), before, "{left}");
    }
}

#[test]
fn a_link_is_refused_and_a_bundle_replaced_however_the_path_ends() {
    for end in ["", "/", "/."] {
        let path = format!("web{end}");
        let sb = Sandbox::new("path-ends");
        sb.good_cargo().good_bindgen();
        sb.old_bundle();
        let out = sb.run(&["build", "-p", "app", "--out", &path], true);
        assert_eq!(out.status.code(), Some(0), "{path}: {}", stderr(&out));
        assert_eq!(beside(&sb), ["web"], "{path}");

        fs::rename(sb.out_dir(), sb.root.join("real")).expect("move the bundle");
        symlink("../real", sb.out_dir()).expect("link to it");
        let before = (describe(&sb.out_dir()), describe(&sb.root.join("real")));
        let out = sb.run(&["build", "-p", "app", "--out", &path], true);
        assert_eq!(out.status.code(), Some(14), "{path} is a link: {}", stderr(&out));
        assert_eq!((describe(&sb.out_dir()), describe(&sb.root.join("real"))), before, "{path}");
    }
}

#[test]
fn a_folder_the_tool_may_not_read_is_exit_13_and_kept() {
    for (folder, message) in [("web.partial", "still the earlier bundle"), ("web", "cannot read")] {
        let sb = Sandbox::new("unreadable-folder");
        sb.good_cargo().good_bindgen();
        sb.old_bundle();
        let at = sb.proj().join(folder);
        fs::create_dir_all(&at).expect("make the folder");
        fs::write(at.join("notes.txt"), "theirs").expect("write");
        let before = (describe(&at), describe(&sb.out_dir()));
        let mode = fs::metadata(&at).expect("stat").permissions();
        fs::set_permissions(&at, fs::Permissions::from_mode(0o000)).expect("chmod");
        let out = sb.run(&["build", "-p", "app", "--out", "web"], true);
        fs::set_permissions(&at, mode).expect("chmod back");
        assert_eq!(out.status.code(), Some(13), "{folder}: {}", stderr(&out));
        assert!(stderr(&out).contains(message), "{folder}: {}", stderr(&out));
        assert_eq!((describe(&at), describe(&sb.out_dir())), before, "{folder}");
    }
}

#[test]
fn an_earlier_bundle_with_a_read_only_folder_is_exit_13_and_whole() {
    for folder in ["snippets/deep", "snippets", ""] {
        let sb = Sandbox::new("read-only-in-bundle");
        sb.good_cargo().good_bindgen();
        sb.old_bundle();
        fs::create_dir_all(sb.out_dir().join("snippets/deep")).expect("make folders");
        for file in ["a.js", "snippets/a.js", "snippets/deep/a.js"] {
            fs::write(sb.out_dir().join(file), "old").expect("write");
        }
        let at = sb.out_dir().join(folder);
        let chmod = |to: u32| fs::set_permissions(&at, fs::Permissions::from_mode(to)).expect("chmod");
        chmod(0o555);
        let before = describe(&sb.out_dir());
        let out = sb.run(&["build", "-p", "app", "--out", "web"], true);
        let after = describe(&sb.out_dir());
        chmod(0o755);
        assert_eq!(out.status.code(), Some(13), "{folder:?}: {}", stderr(&out));
        assert!(stderr(&out).contains(folder) && stderr(&out).contains("Nothing was removed"), "{folder:?}: {}", stderr(&out));
        assert_eq!(after, before, "{folder:?}: the earlier bundle is as it was");
        assert_eq!(beside(&sb), ["web"], "{folder:?}");

        let next = sb.run(&["build", "-p", "app", "--out", "web"], true);
        assert_eq!(next.status.code(), Some(0), "{folder:?}, writable again: {}", stderr(&next));
        assert!(!sb.out_dir().join("snippets").exists(), "{folder:?}: nothing of it is in the new bundle");
    }
}

#[test]
fn a_finished_folder_that_cannot_be_renamed_is_exit_13_and_the_next_build_takes_it() {
    let sb = Sandbox::new("no-rename");
    sb.good_cargo().good_bindgen();
    let bindgen = fs::read_to_string(sb.root.join("bin/wasm-bindgen")).expect("read fake");
    sb.fake("wasm-bindgen", &format!("{bindgen}\nchmod 555 ."));
    let out = sb.run(&["build", "-p", "app", "--out", "web"], true);
    fs::set_permissions(sb.proj(), fs::Permissions::from_mode(0o755)).expect("chmod back");
    assert_eq!(out.status.code(), Some(13), "{}", stderr(&out));
    assert!(stderr(&out).contains("cannot rename to"), "{}", stderr(&out));
    assert!(!sb.out_dir().exists() && fs::read_dir(sb.partial()).expect("still there").next().is_none(), "emptied, so not locked out");

    sb.good_bindgen();
    let next = sb.run(&["build", "-p", "app", "--out", "web"], true);
    assert_eq!(next.status.code(), Some(0), "{}", stderr(&next));
    assert_eq!(beside(&sb), ["web"]);
}

#[test]
fn an_empty_read_only_folder_or_a_left_probe_in_the_earlier_bundle_is_no_obstacle() {
    let sb = Sandbox::new("no-obstacle");
    sb.good_cargo().good_bindgen();
    sb.old_bundle();
    let empty = sb.out_dir().join("empty");
    fs::create_dir(&empty).expect("make a folder");
    fs::set_permissions(&empty, fs::Permissions::from_mode(0o555)).expect("chmod");
    fs::write(sb.out_dir().join(".rune-web-build.probe"), "").expect("write");
    let out = sb.run(&["build", "-p", "app", "--out", "web"], true);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert!(!empty.exists() && !sb.out_dir().join(".rune-web-build.probe").exists());
}

#[test]
fn a_folder_that_only_looks_like_ours_is_exit_14_and_kept() {
    // The folder, the file in it that would make it ours, and what that file says.
    let cases = [
        ("web", ".rune-web-build", "my notes"),
        ("web", ".rune-web-build", ""),
        ("web.partial", SIGN, "my notes"),
        ("web.partial", SIGN, ""),
        // A finished bundle somebody moved there: this tool wrote it, and it is theirs to keep.
        ("web.partial", ".rune-web-build", MARK),
    ];
    for (folder, file, says) in cases {
        let sb = Sandbox::new("looks-like-ours");
        sb.good_cargo().good_bindgen();
        let at = sb.proj().join(folder);
        fs::create_dir(&at).expect("make the folder");
        fs::write(at.join(file), says).expect("write");
        fs::write(at.join("notes.txt"), "theirs").expect("write");
        let before = describe(&at);
        let out = sb.run(&["build", "-p", "app", "--out", "web"], true);
        assert_eq!(out.status.code(), Some(14), "{folder}/{file} {says:?}: {}", stderr(&out));
        assert_eq!(describe(&at), before, "{folder}/{file} {says:?}");
        assert_eq!(beside(&sb), [folder], "{folder}/{file} {says:?}");
    }
}

#[test]
fn an_out_with_the_name_of_a_working_folder_is_exit_2() {
    for name in ["web.partial", "web.PARTIAL", "web.partial/"] {
        let sb = Sandbox::new("out-partial");
        sb.good_cargo().good_bindgen();
        let out = sb.run(&["build", "-p", "app", "--out", name], true);
        assert_eq!(out.status.code(), Some(2), "{name}: {}", stderr(&out));
        assert!(beside(&sb).is_empty(), "{name}");
    }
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

const RUNE_LOCK: &str = "\n[[package]]\nname = \"rune\"\nversion = \"0.0.1\"\nsource = \"git+https://github.com/anomalyco/rune?rev=85ff08c#85ff08c8e227c109537c6e6c2aa177ff53583ddd\"\n";

impl Sandbox {
    /// Rune in the lockfile, and a `rune` that says it is `version`.
    fn rune(&self, version: &str, split: &str) -> &Self {
        fs::write(self.proj().join("Cargo.lock"), format!("{LOCK}{RUNE_LOCK}")).expect("write lock");
        self.fake("rune", &format!("if [ \"$1\" = --version ]; then echo '{version}'; exit 0; fi\n{split}"))
    }

    /// A `rune split` that does what the real one does, as far as this tool can see: `--out-dir` gets `main`, two
    /// chunks with a name section and the manifest; `--finalize-manifest` names the chunks anew and marks `main`. Both
    /// compress every file, only for its size, if there is a `brotli` on `PATH`. It uses the shell's builtins alone,
    /// and `/bin/cp` and `/bin/mv` by path: it is run without a `PATH`.
    fn good_rune(&self) -> &Self {
        self.rune(
            "rune 0.0.1 (85ff08c8e227)",
            r#"echo "$*" >> "$PWD/rune-args"
if command -v brotli > /dev/null; then brotli; fi
manifest() { printf '{"build_id":"0123456789abcdef","chunks":[{"brotli_bytes":null,"file":"%s","hash":"h","imports":["shared"],"name":"inbox","raw_bytes":1,"split_points":["p"]}],"main":{"brotli_bytes":null,"file":"main.wasm","hash":"m","raw_bytes":1},"shared":{"brotli_bytes":null,"file":"%s","hash":"s","imports":[],"name":"shared","raw_bytes":1,"split_points":[]}}\n' "$1" "$2"; }
if [ "$2" = --finalize-manifest ]; then
  cd "$3" && /bin/mv inbox.old.wasm inbox.new.wasm && /bin/mv shared.old.wasm shared.new.wasm && printf stamp >> main.wasm
  manifest inbox.new.wasm shared.new.wasm > split-manifest.json
else
  mkdir=/bin/mkdir; $mkdir "$4" && /bin/cp "$2" "$4/main.wasm" && cd "$4"
  printf '\0asm\001\0\0\0\001\004\001\140\0\0\0\006\004namex' > inbox.old.wasm
  printf '\0asm\001\0\0\0\0\005\004keep\0\005\004name' > shared.old.wasm
  manifest inbox.old.wasm shared.old.wasm > split-manifest.json
fi"#,
        )
    }

    /// A `brotli` that says it ran.
    fn brotli(&self) -> &Self {
        self.fake("brotli", &format!("echo ran >> '{}'", self.root.join("brotli-ran").display()))
    }

    /// A cargo as [`Self::good_cargo`], that keeps the `RUSTFLAGS` it was given.
    fn cargo_with_flags(&self) -> &Self {
        self.cargo(&format!("printf '%s' \"$RUSTFLAGS\" > \"$PWD/rustflags\"; {}", artifact(APP, "cdylib", "app", "app.wasm")))
    }
}

/// The names in `dir`, sorted, without the compressed copies.
fn bundle(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> =
        fs::read_dir(dir).expect("read bundle").map(|e| e.expect("entry").file_name().to_string_lossy().into_owned()).collect();
    names.retain(|n| !Path::new(n).extension().is_some_and(|e| e == "gz" || e == "br"));
    names.sort();
    names
}

#[test]
fn a_split_build_compresses_each_chunk_once_and_the_manifest_has_those_sizes() {
    let sb = Sandbox::new("split");
    sb.cargo_with_flags().good_bindgen().good_rune().brotli();
    let out = sb.run(&["build", "-p", "app", "--out", "web", "--split", "--json"], true);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let web = sb.out_dir();
    assert_eq!(bundle(&web), [".rune-web-build", "app.js", "app_bg.wasm", "inbox.new.wasm", "shared.new.wasm", "split-manifest.json"]);
    let flags = fs::read_to_string(sb.proj().join("rustflags")).expect("flags");
    assert_eq!(flags, "--cfg rune_wasm_split -C link-arg=--emit-relocs -C link-arg=--no-merge-data-segments");
    assert!(!sb.root.join("brotli-ran").exists(), "rune compressed the chunks a second time");

    // Without the name section, and with every other byte.
    assert_eq!(fs::read(web.join("inbox.new.wasm")).expect("chunk"), b"\0asm\x01\0\0\0\x01\x04\x01\x60\0\0");
    assert_eq!(fs::read(web.join("shared.new.wasm")).expect("chunk"), b"\0asm\x01\0\0\0\0\x05\x04keep");
    assert!(fs::read(web.join("app_bg.wasm")).expect("main").ends_with(b"stamp"), "main is the one rune finished");

    let report: Value = serde_json::from_slice(&out.stdout).expect("stdout is JSON");
    let steps: Vec<&str> = report["steps"].as_array().expect("steps").iter().map(|s| s["name"].as_str().expect("name")).collect();
    assert_eq!(steps, ["cargo", "rune split", "wasm-bindgen", "wasm-opt", "rune finalize", "compress"]);
    let files = report["files"].as_array().expect("files");
    let manifest: Value = serde_json::from_slice(&fs::read(web.join("split-manifest.json")).expect("manifest")).expect("JSON");
    assert_eq!(manifest["main"]["file"], "app_bg.wasm");
    for entry in [&manifest["main"], &manifest["shared"], &manifest["chunks"][0]] {
        let name = entry["file"].as_str().expect("file");
        let bytes = fs::read(web.join(name)).expect("file of the manifest");
        assert_eq!(entry["raw_bytes"], bytes.len(), "{name}");
        assert_eq!(entry["brotli_bytes"], fs::metadata(web.join(format!("{name}.br"))).expect("br").len(), "{name}");
        assert_eq!(read_br(&web.join(format!("{name}.br"))), bytes, "{name}");
        let reported = files.iter().find(|f| f["path"] == name).expect("in the report");
        assert_eq!(entry["brotli_bytes"], reported["brotli_bytes"], "{name}");
        let sum = Command::new("sha256sum").arg(web.join(name)).output().expect("sha256sum");
        assert!(sum.stdout.starts_with(entry["sha256"].as_str().expect("sha256").as_bytes()), "{name}");
    }
    assert_eq!(manifest["chunks"][0]["imports"][0], "shared", "what rune wrote is kept");
    assert_eq!(read_br(&web.join("split-manifest.json.br")), fs::read(web.join("split-manifest.json")).expect("manifest"));
    assert!(files.iter().any(|f| f["path"] == "split-manifest.json"));
}

#[test]
fn a_chunk_tag_is_given_to_rune_and_names_the_manifest() {
    let sb = Sandbox::new("split-tag");
    sb.good_cargo().good_bindgen().good_rune();
    let out = sb.run(&["build", "-p", "app", "--out", "web", "--name", "app-webgl", "--split", "--chunk-tag", "webgl"], true);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert!(sb.out_dir().join("split-manifest-webgl.json").is_file() && !sb.out_dir().join("split-manifest.json").exists());
    let args = fs::read_to_string(sb.proj().join("rune-args")).expect("rune ran");
    assert_eq!(args.lines().filter(|l| l.ends_with("--chunk-tag webgl")).count(), 2, "{args}");

    for args in [&["--chunk-tag", "webgl"][..], &["--split", "--chunk-tag", "../x"]] {
        let out = sb.run(&[&["build", "-p", "app", "--out", "web"], args].concat(), true);
        assert_eq!(out.status.code(), Some(2), "{args:?}: {}", stderr(&out));
    }
}

#[test]
fn wasm_opt_runs_on_main_and_on_every_chunk() {
    let sb = Sandbox::new("split-opt");
    sb.good_cargo().good_bindgen().good_rune().fake(
        "wasm-opt",
        "if [ \"$1\" = --version ]; then echo 'wasm-opt version 126 (version_126)'; exit 0; fi
while [ $# -gt 3 ]; do shift; done; echo \"${1##*/}\" >> \"$PWD/optimized\"; cp \"$1\" \"$3\"; printf opt >> \"$3\"",
    );
    let out = sb.run(&["build", "-p", "app", "--out", "web", "--split", "--opt", "z"], true);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(fs::read_to_string(sb.proj().join("optimized")).expect("ran"), "app_bg.wasm\nshared.old.wasm\ninbox.old.wasm\n");
    for chunk in ["shared.new.wasm", "inbox.new.wasm"] {
        assert!(fs::read(sb.out_dir().join(chunk)).expect("chunk").ends_with(b"opt"), "{chunk}");
    }
}

#[test]
fn split_without_rune_on_path_is_exit_18_and_cargo_never_runs() {
    let sb = Sandbox::new("rune-missing");
    sb.old_bundle();
    sb.cargo("touch \"$PWD/cargo-ran\"").good_bindgen().good_rune();
    fs::remove_file(sb.root.join("bin/rune")).expect("remove rune");
    let out = sb.run(&["build", "-p", "app", "--out", "web", "--split"], true);
    assert_eq!(out.status.code(), Some(18), "{}", stderr(&out));
    assert!(stderr(&out).contains("-p rune-cli"), "{}", stderr(&out));
    assert!(!sb.proj().join("cargo-ran").exists());
    sb.nothing_left_behind();
}

#[test]
fn a_rune_that_is_not_the_lockfiles_is_exit_19() {
    let sb = Sandbox::new("rune-version");
    sb.cargo("touch \"$PWD/cargo-ran\"").good_bindgen();
    for version in ["rune 0.0.1 (0123456789ab)", "rune 0.0.1"] {
        sb.rune(version, "exit 1");
        let out = sb.run(&["build", "-p", "app", "--out", "web", "--split"], true);
        assert_eq!(out.status.code(), Some(19), "{version}: {}", stderr(&out));
        assert!(stderr(&out).contains("85ff08c8e227c109537c6e6c2aa177ff53583ddd"), "{}", stderr(&out));
    }
    fs::write(sb.proj().join("Cargo.lock"), LOCK).expect("a lockfile without rune");
    let out = sb.run(&["build", "-p", "app", "--out", "web", "--split"], true);
    assert_eq!(out.status.code(), Some(19), "{}", stderr(&out));
    assert!(!sb.proj().join("cargo-ran").exists());
    sb.nothing_left_behind();
}

#[test]
fn a_rune_split_that_fails_or_names_a_bad_file_is_exit_20() {
    let sb = Sandbox::new("rune-fails");
    sb.good_cargo().good_bindgen();
    let writes = |file: &str| {
        format!(
            "/bin/mkdir \"$4\"; /bin/cp \"$2\" \"$4/main.wasm\"; echo '{{\"main\":{{\"file\":\"main.wasm\"}},\"chunks\":[{{\"file\":\"{file}\"}}]}}' > \"$4/split-manifest.json\""
        )
    };
    for split in ["echo 'no split points' >&2; exit 1", "exit 0", &writes("../../app.wasm"), &writes("app.js")] {
        sb.rune("rune 0.0.1 (85ff08c8e227)", split);
        let out = sb.run(&["build", "-p", "app", "--out", "web", "--split"], true);
        assert_eq!(out.status.code(), Some(20), "{split}: {}", stderr(&out));
        assert!(!split.contains("app.js") || stderr(&out).contains("names app.js, which it didn't write"), "{}", stderr(&out));
        assert!(sb.proj().join("app.wasm").is_file(), "{split}: cargo's file is still there");
        sb.nothing_left_behind();
    }
}

#[test]
fn a_final_manifest_that_names_a_file_rune_did_not_write_is_exit_20() {
    let sb = Sandbox::new("rune-final-missing");
    sb.good_cargo().good_bindgen().rune(
        "rune 0.0.1 (85ff08c8e227)",
        r#"manifest() { echo "{\"main\":{\"file\":\"main.wasm\"},\"chunks\":[$1]}" > split-manifest.json; }
if [ "$2" = --finalize-manifest ]; then cd "$3" && manifest '{"file":"gone.wasm"}'
else /bin/mkdir "$4" && /bin/cp "$2" "$4/main.wasm" && cd "$4" && manifest ''; fi"#,
    );
    let out = sb.run(&["build", "-p", "app", "--out", "web", "--split"], true);
    assert_eq!(out.status.code(), Some(20), "{}", stderr(&out));
    assert!(stderr(&out).contains("names gone.wasm, which it didn't write"), "{}", stderr(&out));
    sb.nothing_left_behind();
}

#[test]
fn a_budget_can_limit_the_split_manifest() {
    let sb = Sandbox::new("split-budget");
    sb.good_cargo().good_bindgen().good_rune();
    for (raw, code) in [(300_000, 0), (1, 16)] {
        budget(&sb, "split-manifest.json", raw);
        let out = sb.run(&["build", "-p", "app", "--out", "web", "--split", "--budget", "budget.json"], true);
        assert_eq!(out.status.code(), Some(code), "{raw}: {}", stderr(&out));
    }
}

#[test]
fn a_split_build_names_snippet_folders_by_content_everywhere() {
    let sb = Sandbox::new("split-snippets");
    let build = |text: &str| {
        sb.good_cargo().good_rune().fake(
            "wasm-bindgen",
            &format!(
                "if [ \"$1\" = --version ]; then echo 'wasm-bindgen 0.2.129'; exit 0; fi
while [ $# -gt 1 ]; do case \"$1\" in --out-dir) dir=$2;; esac; shift; done; cd \"$dir\"; mkdir -p snippets/c-0123456789abcdef
printf '{text}' > snippets/c-0123456789abcdef/x.js
echo \"import {{ x }} from './snippets/c-0123456789abcdef/x.js';\" > app.js; cp app.js app.d.ts
printf '\\0asm\\001\\0\\0\\0\\002\\045./snippets/c-0123456789abcdef/x.js000' > app_bg.wasm"
            ),
        );
        let out = sb.run(&["build", "-p", "app", "--out", "web", "--split"], true);
        assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
        let [folder] = bundle(&sb.out_dir().join("snippets")).try_into().expect("one folder");
        for file in ["app.js", "app.d.ts", "app_bg.wasm"] {
            let bytes = fs::read(sb.out_dir().join(file)).expect("read");
            let text = String::from_utf8_lossy(&bytes);
            assert!(text.contains(&format!("./snippets/{folder}/x.js")) && !text.contains("0123456789abcdef"), "{file}: {text}");
        }
        assert!(sb.out_dir().join("snippets").join(&folder).join("x.js.br").is_file());
        folder
    };
    let one = build("one");
    assert_eq!(build("one"), one);
    assert_ne!(build("two"), one);
}

// The boot check. The tests that load a page need the pinned browser on `PATH`, and fail without it: CI installs it.

const BROWSER: &str = "chrome-headless-shell";

/// Runs `boot` on the folder `web/` with `page` as its `index.html`, in the real browser.
fn boot(sb: &Sandbox, page: &str, args: &[&str]) -> Output {
    fs::create_dir_all(sb.out_dir()).expect("make web");
    fs::write(sb.out_dir().join("index.html"), page).expect("write page");
    let path = format!("{}:{}", sb.root.join("bin").display(), std::env::var("PATH").expect("PATH"));
    Command::new(BIN).args(["boot", "web"]).args(args).current_dir(sb.proj()).env("PATH", path).output().expect("run rune-web-build")
}

/// A page with a canvas on which `script` can draw: `gl` is its WebGL2 context, `draw()` draws a triangle on it.
fn webgl_page(script: &str) -> String {
    format!(
        "<!doctype html><canvas></canvas><script>
const gl = document.querySelector('canvas').getContext('webgl2');
const program = gl.createProgram();
for (const [type, source] of [[gl.VERTEX_SHADER, 'void main() {{ gl_Position = vec4(gl_VertexID % 2, gl_VertexID / 2, 0, 1); }}'],
    [gl.FRAGMENT_SHADER, 'precision lowp float; out vec4 c; void main() {{ c = vec4(1); }}']]) {{
  const shader = gl.createShader(type);
  gl.shaderSource(shader, '#version 300 es\\n' + source); gl.compileShader(shader); gl.attachShader(program, shader);
}}
gl.linkProgram(program); gl.useProgram(program);
const draw = () => gl.drawArrays(gl.TRIANGLES, 0, 3);
{script}
</script>"
    )
}

fn step<'a>(report: &'a Value, name: &str) -> &'a Value {
    report["steps"].as_array().expect("steps").iter().find(|s| s["name"] == name).expect("the step")
}

/// The real thing: the fixture is built for wasm and started in the pinned browser, once as it is and once with the
/// feature that makes it panic.
#[test]
fn the_fixture_boots_and_one_that_panics_is_exit_25() {
    let sb = Sandbox::new("real-boot");
    let build_and_boot = |features: &str| {
        let out_dir = sb.root.join("bundle");
        let out = Command::new(BIN)
            .args(["build", "-p", "hello", "--features", features, "--out"])
            .arg(&out_dir)
            .current_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/hello"))
            .env("CARGO_TARGET_DIR", sb.root.join("target"))
            .output()
            .expect("run rune-web-build");
        assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
        Command::new(BIN).arg("boot").arg(&out_dir).arg("--json").output().expect("run rune-web-build")
    };

    let out = build_and_boot("");
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let report: Value = serde_json::from_slice(&out.stdout).expect("stdout is JSON");
    assert_eq!(report["own_page"], false);
    assert_eq!(step(&report, "webgl2")["ran"], true);
    let (check, frame) = (report["seconds"].as_f64().expect("time"), step(&report, "webgl2")["seconds"].as_f64().expect("time"));
    assert!(frame > 0.0 && check > frame, "{report}");

    let out = build_and_boot("panics");
    assert_eq!(out.status.code(), Some(25), "{}", stderr(&out));
    assert!(stderr(&out).contains("this fixture panics at start"), "{}", stderr(&out));
    assert!(out.stdout.is_empty(), "no report of a check that failed");
}

#[test]
fn the_app_sees_webgpu_only_on_the_webgpu_path() {
    let sb = Sandbox::new("boot-paths");
    let page = webgl_page(
        "if (!('gpu' in navigator)) draw(); else (async () => {
  const device = await (await navigator.gpu.requestAdapter()).requestDevice();
  const context = document.body.appendChild(document.createElement('canvas')).getContext('webgpu');
  context.configure({ device, format: navigator.gpu.getPreferredCanvasFormat() });
  const encoder = device.createCommandEncoder();
  const view = context.getCurrentTexture().createView();
  encoder.beginRenderPass({ colorAttachments: [{ view, loadOp: 'clear', storeOp: 'store' }] }).end();
  device.queue.submit([encoder.finish()]);
})();",
    );
    let out = boot(&sb, &page, &["--json"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let report: Value = serde_json::from_slice(&out.stdout).expect("stdout is JSON");
    assert_eq!(report["own_page"], true);
    assert_eq!(step(&report, "webgl2")["ran"], true);
    assert_eq!(step(&report, "webgpu")["note"], "to the first frame, drawn with webgpu");

    let out = boot(&sb, &page, &["--gpu", "webgpu"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    // An app that has only the other path is not a pass for the one that was asked for.
    let out = boot(&sb, &webgl_page("draw();"), &["--gpu", "webgpu"]);
    assert_eq!(out.status.code(), Some(26), "{}", stderr(&out));
}

#[test]
fn a_machine_without_webgpu_is_reported_or_exit_27_when_it_was_asked_for() {
    let sb = Sandbox::new("boot-no-webgpu");
    let real = std::env::split_paths(&std::env::var_os("PATH").expect("PATH")).map(|d| d.join(BROWSER)).find(|p| p.is_file());
    let real = real.expect("the pinned browser on PATH");
    // On Linux the browser has no adapter without that flag.
    sb.fake(
        BROWSER,
        &format!(
            "for a; do shift; [ \"$a\" = --enable-unsafe-webgpu ] || set -- \"$@\" \"$a\"; done; exec '{}' \"$@\" --disable-features=WebGPU",
            real.display()
        ),
    );
    let out = boot(&sb, &webgl_page("draw();"), &["--json"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let report: Value = serde_json::from_slice(&out.stdout).expect("stdout is JSON");
    assert_eq!(step(&report, "webgpu")["ran"], false);
    assert!(step(&report, "webgpu")["note"].as_str().expect("note").contains("no WebGPU adapter"));
    let out = boot(&sb, &webgl_page("draw();"), &["--gpu", "webgpu"]);
    assert_eq!(out.status.code(), Some(27), "{}", stderr(&out));
}

/// Takes a program with a fragment shader that is not GLSL.
const BAD_PROGRAM: &str = "const bad = gl.createProgram();
for (const [type, source] of [[gl.VERTEX_SHADER, 'void main() { gl_Position = vec4(0); }'], [gl.FRAGMENT_SHADER, 'not GLSL']]) {
  const shader = gl.createShader(type);
  gl.shaderSource(shader, '#version 300 es\\n' + source); gl.compileShader(shader); gl.attachShader(bad, shader);
}
gl.linkProgram(bad); gl.useProgram(null); gl.useProgram(bad);";

/// A page that draws a triangle with WebGPU: `shader` is its WGSL, and `before` runs right before the submit.
fn webgpu_page(shader: &str, before: &str) -> String {
    format!(
        "<!doctype html><canvas></canvas><script type=\"module\">
const device = await (await navigator.gpu.requestAdapter()).requestDevice();
const context = document.querySelector('canvas').getContext('webgpu');
const format = navigator.gpu.getPreferredCanvasFormat();
context.configure({{ device, format }});
const module = device.createShaderModule({{ code: `{shader}` }});
const pipeline = device.createRenderPipeline({{ layout: 'auto', vertex: {{ module }}, fragment: {{ module, targets: [{{ format }}] }} }});
const encoder = device.createCommandEncoder();
const view = context.getCurrentTexture().createView();
const pass = encoder.beginRenderPass({{ colorAttachments: [{{ view, loadOp: 'clear', storeOp: 'store' }}] }});
pass.setPipeline(pipeline); pass.draw(3); pass.end();
const commands = encoder.finish();
{before}
device.queue.submit([commands]);
</script>"
    )
}

const WGSL: &str = "@vertex fn v(@builtin(vertex_index) i: u32) -> @builtin(position) vec4f { return vec4f(f32(i % 2), f32(i / 2), 0, 1); }
@fragment fn f() -> @location(0) vec4f { return vec4f(1); }";

#[test]
fn a_submit_webgpu_refuses_is_no_first_frame_and_the_app_is_told_of_it() {
    let check = |folder: &str, shader: &str, before: &str, code: i32, says: &str| {
        let out = boot(&Sandbox::new(folder), &webgpu_page(shader, before), &["--gpu", "webgpu", "--timeout", "3"]);
        assert_eq!(out.status.code(), Some(code), "{folder}: {}", stderr(&out));
        assert!(stderr(&out).contains(says), "{folder}: {}", stderr(&out));
    };
    // Set after everything before the submit has told its own errors.
    let told = "device.pushErrorScope('validation'); await device.popErrorScope(); await new Promise((r) => setTimeout(r, 100));
let n = 0; device.onuncapturederror = (e) => { e.preventDefault(); console.error(`told ${++n}`); };";
    std::thread::scope(|s| {
        s.spawn(|| check("boot-webgpu-draws", WGSL, "", 0, ""));
        s.spawn(|| check("boot-webgpu-refused", "not WGSL", "", 26, "WebGPU refused a submit"));
        s.spawn(|| check("boot-webgpu-told", "not WGSL", told, 26, "told 1"));
        s.spawn(|| check("boot-webgpu-lost", WGSL, "device.destroy();", 26, "no first frame"));
    });
}

#[test]
fn the_apps_own_get_error_still_has_the_errors_from_before_and_of_its_draws() {
    let sb = Sandbox::new("boot-get-error");
    // An error from before the draw doesn't make the draw a refused one, and each error is told once.
    let page = webgl_page(
        "gl.enable(1); gl.drawElements(gl.TRIANGLES, 3, gl.UNSIGNED_SHORT, 0); draw();
const errors = [gl.getError(), gl.getError(), gl.getError()].sort().join();
if (errors !== [0, gl.INVALID_ENUM, gl.INVALID_OPERATION].join()) throw new Error(`got ${errors}`);",
    );
    let out = boot(&sb, &page, &["--gpu", "webgl2"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
}

#[test]
fn a_page_without_a_first_frame_is_exit_26_and_says_what_it_can() {
    let check = |folder: &str, script: &str| {
        let page = webgl_page(&format!("console.error('no font'); fetch('gone.json').then(() => {{ {script} }});"));
        let out = boot(&Sandbox::new(folder), &page, &["--timeout", "2"]);
        assert_eq!(out.status.code(), Some(26), "{script}: {}", stderr(&out));
        for says in ["within 2 s on the webgl2 path", "no font", "/gone.json"] {
            assert!(stderr(&out).contains(says), "{script}: {says}: {}", stderr(&out));
        }
    };
    // Side by side: each one waits for the whole limit.
    std::thread::scope(|s| {
        s.spawn(|| check("boot-nothing", ""));
        s.spawn(|| check("boot-clear-alone", "gl.clear(gl.COLOR_BUFFER_BIT);"));
        s.spawn(|| check("boot-not-on-the-canvas", "gl.bindFramebuffer(gl.FRAMEBUFFER, gl.createFramebuffer()); draw();"));
        // Without a program that linked, and with one but without the buffer the draw reads.
        s.spawn(|| check("boot-shader-refused", &format!("{BAD_PROGRAM} draw();")));
        s.spawn(|| check("boot-draw-refused", "gl.drawElements(gl.TRIANGLES, 3, gl.UNSIGNED_SHORT, 0);"));
        s.spawn(|| check("boot-canvas-not-in-the-page", "gl.canvas.remove(); draw();"));
        s.spawn(|| check("boot-endless-loop", "draw(); for (;;);"));
    });
}

#[test]
fn an_error_nothing_caught_is_exit_25_also_right_after_the_first_draw() {
    let sb = Sandbox::new("boot-throws");
    for script in [
        "throw new Error('boom');",
        "Promise.reject(new Error('boom'));",
        "draw(); throw new Error('boom');",
        "draw(); requestAnimationFrame(() => { throw new Error('boom'); });",
        "try { console.error('panicked at a.rs:1:1: boom'); throw 1; } catch {} draw();",
    ] {
        let out = boot(&sb, &webgl_page(script), &["--gpu", "webgl2"]);
        assert_eq!(out.status.code(), Some(25), "{script}: {}", stderr(&out));
        assert!(stderr(&out).contains("boom"), "{script}: {}", stderr(&out));
    }
}

#[test]
fn a_missing_browser_is_exit_21_and_another_version_exit_22_and_both_name_the_pinned_archive() {
    let sb = Sandbox::new("boot-browser");
    sb.old_bundle();
    fs::write(sb.out_dir().join("app.js"), "").expect("write glue");
    let missing = sb.run(&["boot", "web"], false);
    assert_eq!(missing.status.code(), Some(21), "{}", stderr(&missing));
    sb.fake(BROWSER, "echo 'Google Chrome for Testing 1.2.3.4'");
    let other = sb.run(&["boot", "web"], false);
    assert_eq!(other.status.code(), Some(22), "{}", stderr(&other));
    assert!(stderr(&other).contains("1.2.3.4"));
    for out in [missing, other] {
        let says = stderr(&out);
        assert!(says.contains("https://storage.googleapis.com/chrome-for-testing-public/") && says.contains("SHA-256"), "{says}");
    }
}

#[test]
fn a_browser_that_ends_early_is_exit_23_with_what_it_said() {
    let sb = Sandbox::new("boot-browser-ends");
    let version = Command::new(BROWSER).arg("--version").output().expect("the pinned browser on PATH");
    let version = String::from_utf8_lossy(&version.stdout).trim().to_string();
    sb.fake(
        BROWSER,
        &format!("if [ \"$1\" = --version ]; then echo '{version}'; exit 0; fi; echo 'libnss3.so: cannot open' >&2; exit 127"),
    );
    let out = boot(&sb, "", &[]);
    assert_eq!(out.status.code(), Some(23), "{}", stderr(&out));
    assert!(stderr(&out).contains("libnss3.so: cannot open"), "{}", stderr(&out));

    // A real one without a library doesn't get as far as its version. It is not another version.
    sb.fake(BROWSER, "echo 'libnss3.so: cannot open' >&2; exit 127");
    let out = boot(&sb, "", &[]);
    assert_eq!(out.status.code(), Some(23), "{}", stderr(&out));
    assert!(stderr(&out).contains("libnss3.so: cannot open"), "{}", stderr(&out));
    assert!(!stderr(&out).contains("https://"), "advice to install it again: {}", stderr(&out));
}

#[test]
fn a_folder_with_no_or_several_apps_is_exit_24() {
    let sb = Sandbox::new("boot-no-bundle");
    let boots = |says: &str| {
        let out = sb.run(&["boot", "web"], false);
        assert_eq!(out.status.code(), Some(24), "{}", stderr(&out));
        assert!(stderr(&out).contains(says), "{says}: {}", stderr(&out));
    };
    boots("cannot boot web");
    sb.old_bundle();
    boots("not a bundle");
    for file in ["app.js", "two.js", "two_bg.wasm"] {
        fs::write(sb.out_dir().join(file), "").expect("write");
    }
    boots("2 modules (app, two)");
}
