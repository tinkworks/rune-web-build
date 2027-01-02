//! The key over everything a build reads, seen from outside. With fake programs, each input in the key is changed
//! and has to give a new one. With the real ones, `strace` lists the files a build opens, and each has to be in the key.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::{Value, json};

const BIN: &str = env!("CARGO_BIN_EXE_rune-web-build");
const RECORD: &str = ".rune-web-build.key";

/// An empty folder under `CARGO_TARGET_TMPDIR`. Its real path, as cargo writes paths.
fn scratch(name: &str) -> PathBuf {
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join("reuse").join(name);
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).expect("make scratch");
    fs::canonicalize(root).expect("scratch")
}

fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().expect("parent")).expect("make folder");
    fs::write(path, text).expect("write");
}

fn append(path: &Path, text: &str) {
    let mut now = fs::read(path).expect("read");
    now.extend(text.as_bytes());
    fs::write(path, now).expect("write");
}

fn copy(from: &Path, to: &Path) {
    fs::create_dir_all(to).expect("make folder");
    for entry in fs::read_dir(from).expect("read folder") {
        let entry = entry.expect("entry");
        let target = to.join(entry.file_name());
        if entry.file_type().expect("type").is_dir() {
            copy(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).expect("copy");
        }
    }
}

fn report(out: &Output) -> Value {
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
    serde_json::from_slice(&out.stdout).expect("stdout is JSON")
}

fn record(bundle: &Path) -> Value {
    serde_json::from_slice(&fs::read(bundle.join(RECORD)).expect("record")).expect("the record is JSON")
}

/// The names of everything in the key of `bundle`.
fn inputs(bundle: &Path) -> BTreeSet<String> {
    let record = record(bundle);
    ["inputs", "tracked"].iter().flat_map(|part| record[part].as_object().expect("object").keys().cloned().collect::<Vec<_>>()).collect()
}

// With fake programs.

/// A workspace like the fixture `reach`, with a cargo that answers from files in `says/` and leaves the notes the real
/// one does. Nothing of the caller's environment is in it.
struct Fake {
    root: PathBuf,
    program: PathBuf,
    /// The build's flags, and its variables beside `PATH` and `HOME`.
    flags: BTreeMap<&'static str, String>,
    variables: BTreeMap<String, String>,
    /// The folder it is run from.
    here: PathBuf,
}

const CARGO: &str = r#"case "$1" in
-vV) cat "$ROOT/says/cargo" ;;
locate-project) echo "$ROOT/w/Cargo.toml" ;;
metadata) cat "$ROOT/says/metadata" ;;
build) echo ran >> "$ROOT/built"; . "$ROOT/says/build"; cat "$ROOT/says/messages" ;;
esac"#;

const BINDGEN: &str = r#"if [ "$1" = --version ]; then echo 'wasm-bindgen 0.2.129'; exit 0; fi
while [ $# -gt 1 ]; do case "$1" in --out-dir) dir=$2;; --out-name) name=$2;; esac; shift; done
cp "$1" "$dir/${name}_bg.wasm"; echo 'export {};' > "$dir/$name.js""#;

const WASM_OPT: &str = r#"if [ "$1" = --version ]; then echo 'wasm-opt version 126 (version_126)'; exit 0; fi
while [ $# -gt 3 ]; do shift; done; cp "$1" "$3""#;

const RUNE: &str = r#"if [ "$1" = --version ]; then echo 'rune 0.0.1 (85ff08c8e227)'; exit 0; fi
if [ "$2" = --finalize-manifest ]; then exit 0; fi
/bin/mkdir "$4"; /bin/cp "$2" "$4/main.wasm"
echo '{"build_id":"0","chunks":[],"main":{"file":"main.wasm"},"shared":null}' > "$4/split-manifest.json""#;

/// The real one, and a note that it ran.
const GIT: &str = r#"echo ran >> "$ROOT/gits"; PATH=/usr/local/bin:/usr/bin:/bin; exec git "$@""#;

impl Fake {
    fn new(name: &str) -> Self {
        let root = scratch(name);
        let at = |path: &str| root.join(path);
        for (program, script) in [("cargo", CARGO), ("rustc", "cat \"$ROOT/says/rustc\""), ("cc", "cat \"$ROOT/says/cc\"")] {
            Self::program(&root, program, script);
        }
        for (program, script) in [("wasm-bindgen", BINDGEN), ("wasm-opt", WASM_OPT), ("rune", RUNE), ("wrapper", "exec \"$@\"")] {
            Self::program(&root, program, script);
        }
        Self::program(&root, "git", GIT);
        write(&at("says/cargo"), "cargo 1.100.1\nhost: here\n");
        write(&at("says/rustc"), "rustc 1.100.1\nhost: here\n");
        write(&at("says/cc"), "cc 1\n");
        write(&at("says/build"), "");

        let lock = "version = 4\n\n[[package]]\nname = \"wasm-bindgen\"\nversion = \"0.2.129\"\n\n[[package]]\nname = \"rune\"\nversion = \"0.0.1\"\nsource = \"git+https://host/rune#85ff08c8e227c109537c6e6c2aa177ff53583ddd\"\n";
        write(&at("w/Cargo.lock"), lock);
        write(&at("w/Cargo.toml"), "[workspace]\n");
        write(&at("w/rust-toolchain.toml"), "[toolchain]\nchannel = \"1.100.1\"\n");
        write(&at("w/.cargo/config.toml"), "include = [\"more.toml\"]\n[build]\nrustc-wrapper = \"wrapper\"\n");
        write(&at("w/.cargo/more.toml"), "[target.wasm32-unknown-unknown]\nlinker = \"tools/linker\"\n");
        write(&at("w/tools/linker"), "a linker");
        for package in ["app", "dep", "other", "quiet"] {
            write(&at(&format!("w/{package}/Cargo.toml")), "[package]\n");
            write(&at(&format!("w/{package}/src/lib.rs")), "");
        }
        symlink("lib.rs", at("w/app/src/linked.rs")).expect("link");
        write(&at("w/shared/included.txt"), "1");
        write(&at("w/shared/watched/one.txt"), "1");
        write(&at("home/.cargo/config.toml"), "");

        let here = at("w/app");
        let mut fake = Self { program: PathBuf::from(BIN), flags: BTreeMap::new(), variables: BTreeMap::new(), here, root };
        for (flag, value) in [("-p", "app"), ("--opt", "z"), ("--name", "app"), ("--chunk-tag", "tag"), ("--split", "")] {
            fake.flags.insert(flag, value.to_string());
        }
        fake.variables.insert("RUSTFLAGS".to_string(), "-Copt-level=3".to_string());
        fake.targets("target");
        fake
    }

    fn program(root: &Path, name: &str, script: &str) {
        let path = root.join("bin").join(name);
        write(&path, &format!("#!/bin/sh\n{script}\n"));
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("chmod");
    }

    fn at(&self, path: &str) -> PathBuf {
        self.root.join(path)
    }

    fn bundle(&self) -> PathBuf {
        self.at("w/app/web")
    }

    /// Makes `w/<folder>` cargo's target folder, with a build of `app` in it.
    fn targets(&self, folder: &str) {
        self.targets_with(folder, folder, "release");
    }

    /// The same for another profile, with what cargo needs on the way in `w/<build>` (its `build.build-dir`).
    fn targets_with(&self, folder: &str, build: &str, profile: &str) {
        let w = self.at("w").display().to_string();
        let (target, build) = (format!("{w}/{folder}"), format!("{w}/{build}"));
        let release = format!("{target}/wasm32-unknown-unknown/{profile}");
        let units = Path::new(&build).join("wasm32-unknown-unknown").join(profile).join("build");
        let id = |p: &str| format!("path+file:///w/{p}#0.1.0");
        let package = |p: &str| json!({ "id": id(p), "source": null, "manifest_path": format!("{w}/{p}/Cargo.toml") });
        let metadata = json!({
            "packages": [package("app"), package("dep"), package("other"), package("quiet")],
            "workspace_members": [id("app"), id("dep"), id("other"), id("quiet")],
            "resolve": { "nodes": [
                { "id": id("app"), "deps": [
                    { "pkg": id("dep"), "dep_kinds": [{ "kind": null }] },
                    { "pkg": id("quiet"), "dep_kinds": [{ "kind": null }] },
                ] },
                { "id": id("dep"), "deps": [] },
                { "id": id("quiet"), "deps": [] },
                { "id": id("other"), "deps": [{ "pkg": id("app"), "dep_kinds": [{ "kind": null }] }] },
            ] },
            "workspace_root": w,
            "target_directory": target,
            "build_directory": build,
        });
        write(&self.at("says/metadata"), &metadata.to_string());

        write(&Path::new(&release).join("app.wasm"), "\0asm\u{1}\0\0\0");
        write(&Path::new(&release).join("app.d"), &format!("{release}/app.wasm: {w}/app/src/lib.rs {w}/app/../shared/included.txt\n"));
        write(&units.join("app/0/out/app.d"), "app.wasm: app/src/lib.rs\n\napp/src/lib.rs:\n\n# env-dep:GREETING\n");
        // Of a library there is no copy, and only rustc's note.
        let library = units.join("dep/3/out/libdep-3.rlib");
        write(&library.with_file_name("dep-3.d"), "libdep-3.rlib: dep/src/lib.rs\n\ndep/src/lib.rs:\n\n# env-dep:DEP_GREETING\n");
        let script = units.join("dep/1");
        write(&script.join("run/stdout"), "cargo::rerun-if-changed=../shared/watched\ncargo::rerun-if-env-changed=TWEAK\n");
        // This one tells cargo of nothing it reads.
        let quiet = units.join("quiet/2");
        write(&quiet.join("run/stdout"), "cargo::rustc-cfg=quiet\n");
        let messages = [
            json!({ "reason": "build-script-executed", "package_id": id("dep"), "out_dir": script.join("out") }),
            json!({ "reason": "build-script-executed", "package_id": id("quiet"), "out_dir": quiet.join("out") }),
            json!({ "reason": "compiler-artifact", "package_id": id("dep"), "target": { "kind": ["lib"], "name": "dep" }, "filenames": [library] }),
            json!({ "reason": "compiler-artifact", "package_id": id("app"), "target": { "kind": ["cdylib"], "name": "app" }, "filenames": [format!("{release}/app.wasm")] }),
        ];
        write(&self.at("says/messages"), &messages.map(|message| format!("{message}\n")).concat());
    }

    fn run(&self, more: &[&str]) -> Output {
        let mut cmd = Command::new(&self.program);
        cmd.args(["build", "--json", "--out"]).arg(self.bundle()).args(more);
        for (flag, value) in &self.flags {
            cmd.arg(flag).args(Some(value).filter(|v| !v.is_empty()));
        }
        cmd.current_dir(&self.here)
            .env_clear()
            .env("PATH", format!("{}:/usr/bin:/bin", self.at("bin").display()))
            .env("HOME", self.at("home"))
            .env("ROOT", &self.root)
            .envs(&self.variables)
            .output()
            .expect("run rune-web-build")
    }

    /// How often cargo has built.
    fn builds(&self) -> usize {
        fs::read_to_string(self.at("built")).unwrap_or_default().lines().count()
    }

    /// How often git was asked.
    fn gits(&self) -> usize {
        fs::read_to_string(self.at("gits")).unwrap_or_default().lines().count()
    }

    /// Runs git in the workspace.
    fn git(&self, args: &[&str]) {
        let mut cmd = Command::new("git");
        cmd.args(args).current_dir(self.at("w")).env_clear().env("PATH", "/usr/local/bin:/usr/bin:/bin").env("HOME", self.at("home"));
        let out = cmd.output().expect("run git");
        assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
    }

    /// Runs a build that has to be one, and returns its key.
    fn builds_anew(&self, what: &str) -> String {
        let before = self.builds();
        let report = report(&self.run(&[]));
        assert_eq!((&report["reused"], self.builds()), (&json!(false), before + 1), "{what}: {}", report["key"]);
        report["key"]["digest"].as_str().unwrap_or_else(|| panic!("{what}: no key: {}", report["key"]["why"])).to_string()
    }

    /// Runs a build that has to answer from the earlier bundle, and returns its report.
    fn reuses(&self, what: &str) -> Value {
        let before = self.builds();
        let report = report(&self.run(&[]));
        assert_eq!((&report["reused"], self.builds()), (&json!(true), before), "{what}: {}", report["key"]);
        report
    }
}

/// Changes the input `name` of the key and returns how to undo it. A kind of input this doesn't know is a failure, so
/// that a new one can't come without its case here.
fn change(fake: &mut Fake, name: &str) -> Box<dyn FnOnce(&mut Fake)> {
    let root = fake.root.clone();
    let edit = |path: PathBuf| -> Box<dyn FnOnce(&mut Fake)> {
        let was = fs::read(&path).expect("read input");
        assert!(path.starts_with(&root), "{} is not the test's to change", path.display());
        append(&path, &format!("\n# {name}"));
        Box::new(move |_| fs::write(path, was).expect("undo"))
    };
    let (kind, what) = name.split_once(' ').unwrap_or((name, ""));
    match (kind, what) {
        ("file", path) => edit(PathBuf::from(path)),
        ("link", path) => {
            let (path, was) = (PathBuf::from(path), fs::read_link(path).expect("link"));
            fs::remove_file(&path).expect("remove link");
            symlink("../src/lib.rs", &path).expect("link");
            Box::new(move |_| {
                fs::remove_file(&path).expect("remove link");
                symlink(was, &path).expect("undo");
            })
        }
        ("tree", path) => {
            let new = Path::new(path).join("new.txt");
            write(&new, "");
            Box::new(move |_| fs::remove_file(new).expect("undo"))
        }
        ("left-out", package) => {
            let new = Path::new(package).join("made");
            write(&new.join("CACHEDIR.TAG"), "");
            Box::new(move |_| fs::remove_dir_all(new).expect("undo"))
        }
        ("place", path) => {
            // What was there moves, and a link to it takes its place: the same bytes from elsewhere.
            let (path, moved) = (PathBuf::from(path), PathBuf::from(format!("{path}.moved")));
            fs::rename(&path, &moved).expect("move");
            symlink(&moved, &path).expect("link");
            Box::new(move |_| {
                fs::remove_file(&path).expect("remove link");
                fs::rename(&moved, &path).expect("undo");
            })
        }
        ("variable", variable) => {
            let variable = variable.to_string();
            let was = fake.variables.insert(variable.clone(), "changed".to_string());
            Box::new(move |fake| {
                fake.variables.remove(&variable);
                fake.variables.extend(was.map(|was| (variable, was)));
            })
        }
        ("flag", flag) => {
            let was = fake.flags.clone();
            match flag {
                "--package" => drop(fake.flags.insert("-p", "app@0.1.0".to_string())),
                "--bin" => {
                    fake.flags.insert("--bin", "app".to_string());
                    let messages = fs::read_to_string(fake.at("says/messages")).expect("messages");
                    write(&fake.at("says/messages"), &messages.replace("cdylib", "bin"));
                }
                "--features" => drop(fake.flags.insert("--features", "one".to_string())),
                "--no-default-features" => drop(fake.flags.insert("--no-default-features", String::new())),
                "--profile" => drop(fake.flags.insert("--profile", "small".to_string())),
                "--opt" => drop(fake.flags.insert("--opt", "s".to_string())),
                "--name" => drop(fake.flags.insert("--name", "other".to_string())),
                "--names" => drop(fake.flags.insert("--names", String::new())),
                "--chunk-tag" => drop(fake.flags.insert("--chunk-tag", "other".to_string())),
                // The tag goes with it: it needs `--split`.
                "--split" => fake.flags.retain(|flag, _| !["--split", "--chunk-tag"].contains(flag)),
                new => panic!("change the new flag {new} here"),
            }
            Box::new(|fake| {
                fake.flags = was;
                fake.targets("target");
            })
        }
        ("program", program @ ("cargo" | "rustc")) => edit(fake.at("says").join(program)),
        ("program", "rune-web-build") => {
            let other = fake.at("other-build-of-this-tool");
            fs::copy(BIN, &other).expect("copy the tool");
            append(&other, "\n");
            fake.program = other;
            Box::new(|fake| fake.program = PathBuf::from(BIN))
        }
        ("program", program) => edit(fake.at("bin").join(program)),
        ("system", "") => edit(fake.at("says/cc")),
        ("folder", "of cargo") => {
            fake.variables.insert("HOME".to_string(), fake.at("moved").display().to_string());
            copy(&fake.at("home"), &fake.at("moved"));
            Box::new(|fake| drop(fake.variables.remove("HOME")))
        }
        ("folder", "it is run from") => {
            let other = fake.at("w/other");
            let was = std::mem::replace(&mut fake.here, other);
            Box::new(|fake| fake.here = was)
        }
        ("folder", "of the build") => {
            fake.targets("elsewhere");
            Box::new(|fake| fake.targets("target"))
        }
        _ => panic!("change the new kind of input {name:?} here"),
    }
}

/// The property: whichever input of the key is changed, the key is a new one, and cargo builds. The list of inputs is
/// the one a build recorded, so none can be left out here.
#[test]
fn whichever_input_changes_the_key_is_new_and_undone_it_is_the_old_one() {
    let mut fake = Fake::new("property");
    let first = fake.builds_anew("the first build");
    let names = inputs(&fake.bundle());
    let w = fake.at("w").display().to_string();
    for file in [
        "Cargo.lock",
        "Cargo.toml",
        "rust-toolchain.toml",
        ".cargo/config.toml",
        ".cargo/more.toml",
        "tools/linker",
        "app/Cargo.toml",
        "app/src/lib.rs",
        "dep/src/lib.rs",
        "other/Cargo.toml",
        "shared/included.txt",
    ] {
        assert!(names.contains(&format!("file {w}/{file}")), "{file} is not in the key: {names:#?}");
    }
    for name in [
        "variable GREETING",
        "variable DEP_GREETING",
        "variable TWEAK",
        "variable RUSTFLAGS",
        "program rune",
        "program wasm-opt",
        "program wasm-bindgen",
    ] {
        assert!(names.contains(name), "{name} is not in the key: {names:#?}");
    }
    for name in [
        format!("file {}", fake.at("bin/wrapper").display()),
        format!("tree {w}/shared/watched"),
        format!("left-out {w}/quiet"),
        format!("link {w}/app/src/linked.rs"),
    ] {
        assert!(names.contains(&name), "{name} is not in the key: {names:#?}");
    }

    let mut seen = BTreeSet::from([first.clone()]);
    // This repository's own, which cargo reads too: the scratch folder is under it. They are not the test's to change.
    let repository = Path::new(env!("CARGO_MANIFEST_DIR"));
    let not_ours = [".cargo/config.toml", "rust-toolchain.toml", "Cargo.toml"].map(|f| format!("file {}", repository.join(f).display()));
    for name in names.iter().filter(|name| !not_ours.contains(name)) {
        let undo = change(&mut fake, name);
        assert!(seen.insert(fake.builds_anew(name)), "{name} was changed and the key is an old one");
        undo(&mut fake);
    }
    assert_eq!(fake.builds_anew("everything undone"), first);
    fake.reuses("nothing changed");
}

/// The inputs that are not there yet have no name in the key; when they come, it is a new one too.
#[test]
fn a_file_that_comes_goes_or_moves_gives_a_new_key() {
    let mut fake = Fake::new("comes-and-goes");
    let mut seen = BTreeSet::from([fake.builds_anew("the first build")]);
    let w = fake.at("w");
    for new in ["app/src/new.rs", "app/.hidden", "dep/build.rs", "app/.cargo/config.toml", "app/rust-toolchain", ".cargo/config"] {
        write(&w.join(new), "");
        assert!(seen.insert(fake.builds_anew(new)), "{new} came and the key is an old one");
    }
    fs::rename(w.join("app/src/new.rs"), w.join("app/src/moved.rs")).expect("rename");
    assert!(seen.insert(fake.builds_anew("a renamed file")));
    fs::remove_file(w.join("app/src/moved.rs")).expect("remove");
    assert!(seen.insert(fake.builds_anew("a removed file")));
    fake.variables.insert("CARGO_PROFILE_RELEASE_LTO".to_string(), "fat".to_string());
    assert!(seen.insert(fake.builds_anew("a new variable")));
}

/// Points the link `path` at `to`.
fn relink(path: &Path, to: &str) {
    let _ = fs::remove_file(path);
    symlink(to, path).expect("link");
}

#[test]
fn what_is_behind_a_link_to_a_folder_is_in_the_key() {
    let fake = Fake::new("linked-folder");
    let w = fake.at("w");
    write(&w.join("proto/deep/a.txt"), "1");
    write(&w.join("other-proto/deep/a.txt"), "1");
    relink(&w.join("app/proto"), "../chain");
    relink(&w.join("app/proto-again"), "../proto");
    relink(&w.join("chain"), "proto");
    // Round in circles, and to cargo's output, which each build changes.
    relink(&w.join("proto/deep/up"), "..");
    relink(&w.join("app/src/self"), ".");
    relink(&w.join("app/made"), "../target/wasm32-unknown-unknown/release");
    write(&fake.at("says/build"), "echo x >> \"$ROOT/w/target/wasm32-unknown-unknown/release/log\"");
    fake.builds_anew("the first build");
    fake.reuses("nothing changed");
    append(&w.join("proto/deep/a.txt"), "2");
    fake.builds_anew("a file behind a link");
    fake.reuses("a file behind a link");
    relink(&w.join("chain"), "other-proto");
    fake.builds_anew("the second link of a chain");
    append(&w.join("other-proto/deep/a.txt"), "2");
    fake.builds_anew("a file behind the new end");
    fake.reuses("a file behind the new end");
}

#[test]
fn a_link_outside_the_packages_that_leads_elsewhere_gives_a_new_key() {
    let fake = Fake::new("moved-link");
    let release = fake.at("w/target/wasm32-unknown-unknown/release");
    let shared = fake.at("w/shared");
    for version in ["v1", "v2"] {
        write(&shared.join(version).join("text.txt"), version);
        write(&shared.join(format!("{version}.txt")), version);
    }
    relink(&shared.join("cur.txt"), "v1.txt");
    relink(&shared.join("now"), "v1");
    let note = format!("{}: app/src/lib.rs app/src/../../shared/cur.txt\n", release.join("app.wasm").display());
    write(&release.join("app.d"), &note);
    write(&release.join("build/dep/1/run/stdout"), "cargo::rerun-if-changed=../shared/now\n");
    fake.builds_anew("the first build");
    fake.reuses("nothing changed");
    for link in ["cur.txt", "now"] {
        relink(&shared.join(link), if link == "now" { "v2" } else { "v2.txt" });
        fake.builds_anew(link);
        fake.reuses(link);
    }
}

/// `app/src/../data.txt` is `common/data.txt` when `app/src` is a link, though there is an `app/data.txt` too.
#[test]
fn a_step_back_out_of_a_linked_folder_is_the_file_that_was_read() {
    let fake = Fake::new("linked-step-back");
    let w = fake.at("w");
    write(&w.join("common/src/lib.rs"), "");
    write(&w.join("common/data.txt"), "1");
    write(&w.join("app/data.txt"), "1");
    fs::remove_dir_all(w.join("app/src")).expect("remove folder");
    relink(&w.join("app/src"), "../common/src");
    let release = w.join("target/wasm32-unknown-unknown/release");
    let note = format!("{}: app/src/lib.rs app/src/../data.txt\n", release.join("app.wasm").display());
    write(&release.join("app.d"), &note);
    fake.builds_anew("the first build");
    fake.reuses("nothing changed");
    append(&w.join("common/data.txt"), "2");
    fake.builds_anew("the file that was read");
    fake.reuses("the file that was read");
}

#[test]
fn a_file_behind_a_link_in_the_output_of_a_build_script_is_in_the_key() {
    let fake = Fake::new("linked-output");
    let w = fake.at("w");
    let release = w.join("target/wasm32-unknown-unknown/release");
    let out = release.join("build/dep/1/out");
    write(&w.join("assets/x.txt"), "1");
    write(&out.join("made.rs"), "");
    relink(&out.join("assets"), w.join("assets").to_str().expect("UTF-8"));
    // What a script really makes is new after each build, and no input.
    write(&fake.at("says/build"), "echo x >> \"$ROOT/w/target/wasm32-unknown-unknown/release/build/dep/1/out/made.rs\"");
    let (module, out) = (release.join("app.wasm"), out.display());
    write(&release.join("app.d"), &format!("{}: app/src/lib.rs {out}/made.rs {out}/assets/x.txt\n", module.display()));
    fake.builds_anew("the first build");
    fake.reuses("nothing changed");
    append(&w.join("assets/x.txt"), "2");
    fake.builds_anew("the file behind the link");
    fake.reuses("the file behind the link");
}

/// Cargo looks at everything in a folder that a build script watches, also at what is no input in a package's folder.
#[test]
fn everything_in_a_folder_that_a_build_script_watches_is_in_the_key() {
    let fake = Fake::new("watched");
    let watched = fake.at("w/shared/watched");
    let marker = "rune-web-build 0.1.0\n";
    for (file, text) in [("gen/CACHEDIR.TAG", ""), (".git/HEAD", ""), ("package/Cargo.toml", ""), ("bundle/.rune-web-build", marker)] {
        write(&watched.join(file), text);
        write(&watched.join(file).with_file_name("x.txt"), "1");
    }
    fake.builds_anew("the first build");
    fake.reuses("nothing changed");
    for folder in ["gen", ".git", "package", "bundle"] {
        append(&watched.join(folder).join("x.txt"), "2");
        fake.builds_anew(folder);
        fake.reuses(folder);
    }
}

#[test]
fn an_empty_folder_in_a_folder_that_a_build_script_watches_is_in_the_key() {
    let fake = Fake::new("watched-empty");
    let watched = fake.at("w/shared/watched");
    fake.builds_anew("the first build");
    fake.reuses("nothing changed");
    fs::create_dir_all(watched.join("new/deep")).expect("make folder");
    fake.builds_anew("folders came");
    fake.reuses("folders came");
    fs::rename(watched.join("new/deep"), watched.join("new/other")).expect("rename");
    fake.builds_anew("one has another name");
    fake.reuses("one has another name");
    fs::remove_dir(watched.join("new/other")).expect("remove folder");
    fake.builds_anew("one went");
    fake.reuses("one went");
}

/// What this build writes in a watched folder is no input: else such a build would never be reused. It is gone when the
/// script runs.
#[test]
fn the_bundle_in_a_folder_that_a_build_script_watches_is_not_in_the_key() {
    let fake = Fake::new("watched-output");
    write(&fake.at("w/target/wasm32-unknown-unknown/release/build/dep/1/run/stdout"), "cargo::rerun-if-changed=../app\n");
    fake.builds_anew("the first build");
    fake.reuses("nothing changed");
    write(&fake.at("w/app/new.txt"), "");
    fake.builds_anew("a file beside the output");
    fake.reuses("a file beside the output");
}

/// Somebody else's files can be in cargo's target folder, and cargo looks at them through a link like at any other.
#[test]
fn what_is_behind_a_link_into_the_target_folder_is_in_the_key_where_cargo_looks_at_all() {
    let fake = Fake::new("linked-target");
    let w = fake.at("w");
    for name in ["of-quiet", "of-watched", "of-chain", "deeper/of-folder", "of-app"] {
        write(&w.join("target").join(name).join("x.txt"), "1");
    }
    relink(&w.join("quiet/gen"), "../target/of-quiet");
    relink(&w.join("shared/watched/gen"), "../../target/of-watched");
    relink(&w.join("quiet/chain"), "../chain");
    relink(&w.join("chain"), "target/of-chain");
    // A folder elsewhere that has the link in it.
    write(&w.join("apart/a.txt"), "1");
    relink(&w.join("apart/deeper"), "../target/deeper");
    relink(&w.join("shared/watched/apart"), "../../apart");
    relink(&w.join("quiet/file.txt"), "../target/file.txt");
    write(&w.join("target/file.txt"), "1");
    // Rustc's notes tell what `app` read there.
    relink(&w.join("app/gen"), "../target/of-app");
    fake.builds_anew("the first build");
    fake.reuses("nothing changed");
    for file in ["of-quiet/x.txt", "of-watched/x.txt", "of-chain/x.txt", "deeper/of-folder/x.txt", "file.txt"] {
        append(&w.join("target").join(file), "2");
        fake.builds_anew(file);
        fake.reuses(file);
    }
    append(&w.join("target/of-app/x.txt"), "2");
    fake.reuses("what nobody reads");
}

/// Runs a build that has to be one without a key, twice, and the report says `why`.
fn never_reused(fake: &Fake, what: &str, why: &str) {
    for _ in 0..2 {
        let report = report(&fake.run(&[]));
        assert_eq!((&report["reused"], &report["key"]["digest"]), (&json!(false), &Value::Null), "{what}: {}", report["key"]);
        assert!(report["key"]["why"].as_str().is_some_and(|w| w.contains(why)), "{what}: {}", report["key"]);
    }
}

/// Cargo runs such a build script every time, since each build writes in the target folder. What else is in there, and
/// was read, nobody can tell from cargo's own.
#[test]
fn a_build_script_for_which_cargo_looks_at_the_target_folder_is_never_reused() {
    let fake = Fake::new("target-looked-at");
    let w = fake.at("w");
    let stdout = w.join("target/wasm32-unknown-unknown/release/build/dep/1/run/stdout");
    let why = "target, which each build changes";
    for watched in ["..", "../target", "../shared/around"] {
        relink(&w.join("shared/around"), "../target");
        write(&stdout, &format!("cargo::rerun-if-changed={watched}\n"));
        never_reused(&fake, watched, why);
    }
    fake.targets("target");
    relink(&w.join("quiet/gen"), "../target");
    never_reused(&fake, "a link in a package", why);
    fs::remove_file(w.join("quiet/gen")).expect("remove link");

    // Cargo passes over a package's own `target`, and over no other name.
    fake.targets("quiet/made");
    never_reused(&fake, "a target folder in a package", "quiet/made, which each build changes");
    fs::remove_dir_all(w.join("quiet/made")).expect("remove folder");
    fake.targets("quiet/target");
    fake.builds_anew("the target folder of a package");
    fake.reuses("the target folder of a package");
    // If git doesn't ignore it, cargo follows a link there.
    fs::rename(w.join("quiet/target"), w.join("moved")).expect("move");
    relink(&w.join("quiet/target"), "../moved");
    never_reused(&fake, "a target folder that is a link", "moved, which each build changes");
}

/// A link to what the build itself writes: the key has it before and after.
#[test]
fn a_link_to_a_folder_that_the_build_changes_is_not_reused() {
    let fake = Fake::new("linked-target-changes");
    relink(&fake.at("w/quiet/gen"), "../target/wasm32-unknown-unknown");
    write(&fake.at("says/build"), "echo x >> \"$ROOT/w/target/wasm32-unknown-unknown/release/log\"");
    never_reused(&fake, "a link to cargo's output", "was written during the build");
}

/// With resolver 1, `--no-default-features` is for the package of the current folder, whatever `-p` says.
#[test]
fn another_folder_to_run_from_gives_a_new_key() {
    let mut fake = Fake::new("run-from");
    fake.flags.insert("--no-default-features", String::new());
    let first = fake.builds_anew("in app");
    fake.here = fake.at("w/other");
    assert_ne!(fake.builds_anew("in other"), first);
    fake.reuses("in other");
    fake.here = fake.at("w/app");
    assert_eq!(fake.builds_anew("in app again"), first);
}

/// Cargo allows these names for a profile, and it has folders with the same ones.
#[test]
fn the_variables_of_the_app_are_in_the_key_whatever_the_profile_is_called() {
    for profile in ["out", "deps", "examples", "incremental", "wasm32-unknown-unknown"] {
        let mut fake = Fake::new(&format!("profile-{profile}"));
        fake.flags.insert("--profile", profile.to_string());
        // The second has what cargo needs on the way in a folder of its own.
        for build in ["target", "apart"] {
            fake.targets_with("target", build, profile);
            fake.variables.remove("GREETING");
            fake.builds_anew("the first build");
            fake.reuses("nothing changed");
            fake.variables.insert("GREETING".to_string(), "changed".to_string());
            fake.builds_anew(profile);
            fake.reuses(profile);
        }
    }
}

/// Notes of earlier builds stay in the target folder when cargo gets another one for what it needs on the way.
#[test]
fn the_notes_are_read_where_cargo_builds_and_not_where_it_did() {
    let mut fake = Fake::new("build-dir");
    fake.builds_anew("one folder");
    fake.targets_with("target", "apart", "release");
    let note = fake.at("w/apart/wasm32-unknown-unknown/release/build/app/0/out/app.d");
    write(&note, "app.wasm: app/src/lib.rs\n\napp/src/lib.rs:\n\n# env-dep:FAREWELL\n");
    fake.builds_anew("two folders");
    fake.reuses("two folders");
    fake.variables.insert("FAREWELL".to_string(), "changed".to_string());
    fake.builds_anew("a new variable");
}

/// The build script may have listed the folder before the change, and the key would have what came after it.
#[test]
fn a_watched_folder_that_changes_during_the_build_is_not_reused() {
    let fake = Fake::new("watched-meanwhile");
    write(&fake.at("says/build"), "/bin/mkdir \"$ROOT/w/shared/watched/new\"");
    let report = report(&fake.run(&[]));
    let why = report["key"]["why"].as_str().expect("why");
    assert!(report["key"]["digest"].is_null() && why.contains("was changed during the build"), "{why}");
}

/// The same where a link in the watched folder leads: no file that is left is new, only the folder itself.
#[test]
fn a_folder_behind_a_link_in_a_watched_one_that_changes_during_the_build_is_not_reused() {
    let fake = Fake::new("watched-link-meanwhile");
    let shared = fake.at("w/shared");
    write(&shared.join("more/a.txt"), "1");
    write(&shared.join("more/b.txt"), "1");
    relink(&shared.join("watched/more"), "../more");
    fake.builds_anew("the first build");
    fake.reuses("nothing changed");
    append(&shared.join("more/b.txt"), "2");
    write(&fake.at("says/build"), "/bin/rm \"$ROOT/w/shared/more/a.txt\"");
    let report = report(&fake.run(&[]));
    let why = report["key"]["why"].as_str().expect("why");
    assert!(report["key"]["digest"].is_null() && why.contains("shared/more was changed during the build"), "{why}");
}

/// Cargo looks at the whole folder of a package whose build script names nothing, also at what other builds made there.
#[test]
fn what_a_build_made_in_a_package_is_in_the_key_only_if_its_build_script_names_nothing() {
    let fake = Fake::new("left-out");
    let w = fake.at("w");
    let marker = "rune-web-build 0.1.0\n";
    let hold = [("gen/CACHEDIR.TAG", ""), ("deep/bundle/.rune-web-build", marker), (".git/HEAD", ""), ("package/Cargo.toml", "")];
    for package in ["quiet", "dep"] {
        for (file, text) in hold {
            write(&w.join(package).join(file), text);
            write(&w.join(package).join(file).with_file_name("x.txt"), "1");
        }
    }
    write(&w.join("cache/CACHEDIR.TAG"), "");
    write(&w.join("cache/x.txt"), "1");
    fake.git(&["init", "-q"]);
    relink(&w.join("quiet/linked"), "../cache");
    fake.builds_anew("the first build");
    fake.reuses("nothing changed");
    for file in ["quiet/gen/x.txt", "quiet/deep/bundle/x.txt", "cache/x.txt"] {
        append(&w.join(file), "2");
        fake.builds_anew(file);
        fake.reuses(file);
    }
    write(&w.join("quiet/new/CACHEDIR.TAG"), "");
    fake.builds_anew("such a folder came");
    fake.reuses("such a folder came");
    for file in ["quiet/.git/x.txt", "quiet/package/x.txt", "dep/gen/x.txt", "dep/deep/bundle/x.txt"] {
        append(&w.join(file), "2");
        fake.reuses(file);
    }
}

/// Cargo passes over a package's own `target`, but for the files there that git tracks.
#[test]
fn a_file_that_git_tracks_in_the_target_folder_of_a_package_is_not_passed_over() {
    let fake = Fake::new("tracked-in-target");
    let w = fake.at("w");
    fake.targets("quiet/target");
    write(&w.join("quiet/target/x.txt"), "1");
    write(&w.join(".gitignore"), "target\n");
    fake.git(&["init", "-q"]);
    fake.git(&["add", "-A"]);
    fake.builds_anew("nothing tracked there");
    fake.reuses("nothing tracked there");
    fake.git(&["add", "-f", "quiet/target/x.txt"]);
    never_reused(&fake, "a tracked file", "git tracks files in");
    fake.git(&["rm", "-q", "--cached", "quiet/target/x.txt"]);
    fake.builds_anew("no longer tracked");
    fake.reuses("no longer tracked");
    Fake::program(&fake.root, "git", "echo broken >&2; exit 1");
    never_reused(&fake, "git fails", "for a build script: broken");
}

/// For cargo, a folder in a package is one of its own if git lists its manifest.
#[test]
fn a_folder_whose_manifest_git_ignores_is_in_the_key_if_the_build_script_names_nothing() {
    let fake = Fake::new("ignored-manifest");
    let w = fake.at("w");
    for package in ["quiet", "dep"] {
        write(&w.join(package).join("gen/Cargo.toml"), "");
        write(&w.join(package).join("gen/x.txt"), "1");
    }
    fake.git(&["init", "-q"]);
    fake.builds_anew("a package in a package");
    append(&w.join("quiet/gen/x.txt"), "2");
    fake.reuses("a package in a package");
    write(&w.join(".gitignore"), "**/gen/Cargo.toml\n");
    fake.builds_anew("git ignores its manifest");
    fake.reuses("git ignores its manifest");
    append(&w.join("quiet/gen/x.txt"), "3");
    fake.builds_anew("a file beside an ignored manifest");
    append(&w.join("dep/gen/x.txt"), "2");
    fake.reuses("one in a package whose build script names what it reads");
    Fake::program(&fake.root, "git", "echo broken >&2; exit 1");
    never_reused(&fake, "git fails", "for a build script: broken");
}

/// With an `include`, cargo doesn't ask git and looks at each file that it names.
#[test]
fn what_git_keeps_in_a_package_with_an_include_is_in_the_key_if_the_build_script_names_nothing() {
    let fake = Fake::new("include");
    let head = fake.at("w/quiet/.git/HEAD");
    write(&head, "1");
    fake.builds_anew("the first build");
    append(&head, "2");
    fake.reuses("no include");
    write(&fake.at("w/quiet/Cargo.toml"), "[package]\ninclude = [\"*\"]\n");
    fake.builds_anew("an include");
    fake.reuses("an include");
    append(&head, "3");
    fake.builds_anew("a file of git's");
    assert_eq!(fake.gits(), 0, "git has nothing to say here");
}

#[test]
fn what_a_build_made_in_a_package_and_changes_during_the_build_is_not_reused() {
    let fake = Fake::new("left-out-meanwhile");
    for (meanwhile, why) in [
        ("/bin/rm \"$ROOT/w/quiet/gen/x.txt\"", "gen was changed during the build"),
        ("echo 2 > \"$ROOT/w/quiet/gen/CACHEDIR.TAG\"", "was written during the build"),
        ("/bin/rm -r \"$ROOT/w/quiet/gen\"", "came or went during the build"),
    ] {
        write(&fake.at("w/quiet/gen/CACHEDIR.TAG"), "");
        write(&fake.at("w/quiet/gen/x.txt"), "1");
        write(&fake.at("says/build"), meanwhile);
        let report = report(&fake.run(&[]));
        assert!(report["key"]["digest"].is_null(), "{meanwhile}");
        assert!(report["key"]["why"].as_str().is_some_and(|w| w.contains(why)), "{meanwhile}: {}", report["key"]);
    }
}

#[test]
fn a_manifest_that_a_package_inherits_from_is_in_the_key() {
    let fake = Fake::new("inherits");
    write(&fake.at("w/apart/Cargo.toml"), "[workspace]\n");
    write(&fake.at("w/dep/Cargo.toml"), "[package]\nworkspace = \"../apart\"\nedition.workspace = true\n");
    fake.builds_anew("the first build");
    fake.reuses("nothing changed");
    append(&fake.at("w/apart/Cargo.toml"), "package.edition = \"2024\"\n");
    fake.builds_anew("the workspace that a package names");
    write(&fake.at("Cargo.toml"), "[workspace]\n");
    fake.builds_anew("a workspace above");
    fake.reuses("a workspace above");
}

/// Both have a source in cargo's metadata, but only what is in cargo's home is as the lockfile pins it.
#[test]
fn the_manifest_of_a_vendored_package_is_in_the_key_and_that_of_a_fetched_one_is_not() {
    let fake = Fake::new("vendored");
    let (vendored, fetched) = (fake.at("w/vendor/one/Cargo.toml"), fake.at("home/.cargo/registry/src/index/two-1.0.0/Cargo.toml"));
    let mut metadata: Value = serde_json::from_slice(&fs::read(fake.at("says/metadata")).expect("metadata")).expect("JSON");
    for (name, manifest) in [("one", &vendored), ("two", &fetched)] {
        write(manifest, "[package]\n");
        let source = "registry+https://github.com/rust-lang/crates.io-index";
        let package = json!({ "id": format!("{source}#{name}@1.0.0"), "source": source, "manifest_path": manifest });
        metadata["packages"].as_array_mut().expect("packages").push(package);
    }
    write(&fake.at("says/metadata"), &metadata.to_string());

    fake.builds_anew("the first build");
    fake.reuses("nothing changed");
    append(&vendored, "[features]\ndefault = [\"loud\"]\nloud = []\n");
    fake.builds_anew("the manifest of a vendored package");
    fake.reuses("the manifest of a vendored package");
    let key = inputs(&fake.bundle());
    assert!(!key.contains(&format!("file {}", fetched.display())), "{key:#?}");
}

/// Runs the real cargo in `dir`, without a network, and returns what it says.
fn real_cargo(fake: &Fake, dir: &Path, args: &[&str]) -> Vec<u8> {
    let mut cmd = Command::new(env!("CARGO"));
    cmd.args(args).arg("--offline").current_dir(dir).env("CARGO_HOME", fake.at("home/.cargo")).env("RUSTC_WRAPPER", "");
    let out = cmd.output().expect("run cargo");
    assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
    out.stdout
}

/// With resolver 1, cargo builds `shared` with the feature `loud` that `extra` asks for, though `app` is built without
/// `extra`. `app` reaches that by `section`, which goes into its manifest. Cargo's metadata is the real one here, so
/// that what the tool asks it for counts.
fn features_of_what_is_not_built(name: &str, section: &str) {
    let mut fake = Fake::new(name);
    for flag in ["--split", "--chunk-tag"] {
        fake.flags.remove(flag);
    }
    let w = fake.at("w");
    let package = |dir: &str, name: &str, more: &str| {
        write(&fake.at(dir).join("Cargo.toml"), &format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2018\"\n{more}"));
        write(&fake.at(dir).join("src/lib.rs"), "");
    };
    let root = "[workspace]\nresolver = \"1\"\nmembers = [\"app\", \"dep\", \"quiet\"]\nexclude = [\"shared\", \"wb\", \"other\"]\n\
                [workspace.dependencies]\nextra = { path = \"../extra\" }\n";
    write(&w.join("Cargo.toml"), root);
    let built = "dep = { path = \"../dep\" }\nquiet = { path = \"../quiet\" }\nshared = { path = \"../shared\" }\nwasm-bindgen = { path = \"../wb\" }\n";
    package("w/app", "app", &format!("[dependencies]\n{built}{section}"));
    package("w/dep", "dep", "");
    package("w/quiet", "quiet", "");
    package("w/shared", "shared", "[features]\nloud = []\n");
    write(&w.join("wb/src/lib.rs"), "");
    write(&w.join("wb/Cargo.toml"), "[package]\nname = \"wasm-bindgen\"\nversion = \"0.2.129\"\nedition = \"2018\"\n");
    package("mid", "mid", "[dependencies]\nextra = { path = \"../extra\" }\n");
    let extra = |features: &str| {
        package("extra", "extra", &format!("[dependencies]\nshared = {{ path = \"../w/shared\"{features} }}\n"));
    };
    extra(", features = [\"loud\"]");
    fs::remove_file(w.join("Cargo.lock")).expect("remove the fake's");
    real_cargo(&fake, &w, &["generate-lockfile"]);
    let lock = fs::read(w.join("Cargo.lock")).expect("lock");

    let rustc = Command::new("rustc").arg("-vV").output().expect("run rustc").stdout;
    fs::write(fake.at("says/rustc"), rustc).expect("write");
    let sysroot = Command::new("rustc").args(["--print", "sysroot"]).output().expect("run rustc").stdout;
    let rustc = Path::new(String::from_utf8(sysroot).expect("UTF-8").trim()).join("bin/rustc");
    let real = format!("metadata) RUSTC='{}' exec '{}' \"$@\" --offline ;;", rustc.display(), env!("CARGO"));
    Fake::program(&fake.root, "cargo", &CARGO.replace("metadata) cat \"$ROOT/says/metadata\" ;;", &real));
    // The ids as the real one writes them.
    let messages = fs::read_to_string(fake.at("says/messages")).expect("messages");
    write(&fake.at("says/messages"), &messages.replace("path+file:///w/", &format!("path+file://{}/", w.display())));

    fake.builds_anew("the first build");
    fake.reuses("nothing changed");
    extra("");
    real_cargo(&fake, &w, &["metadata", "--locked", "--format-version", "1"]);
    assert_eq!(fs::read(w.join("Cargo.lock")).expect("lock"), lock, "the lockfile doesn't tell");
    fake.builds_anew("a feature that a package which is not built asks for");
    fake.reuses("a feature that a package which is not built asks for");
    let key = inputs(&fake.bundle());
    for manifest in ["w/app", "w/shared", "extra"] {
        assert!(key.contains(&format!("file {}", fake.at(manifest).join("Cargo.toml").display())), "{manifest}: {key:#?}");
    }
}

#[test]
fn features_that_a_dependency_of_tests_asks_for_are_in_the_key() {
    features_of_what_is_not_built("features-dev", "[dev-dependencies]\nextra.workspace = true\n");
}

#[test]
fn features_that_a_dependency_for_another_system_asks_for_are_in_the_key() {
    features_of_what_is_not_built("features-windows", "[target.'cfg(windows)'.dependencies]\nextra.workspace = true\n");
}

#[test]
fn features_that_a_dependency_of_a_dependency_of_tests_asks_for_are_in_the_key() {
    features_of_what_is_not_built("features-hop", "[dev-dependencies]\nmid = { path = \"../../mid\" }\n");
}

#[test]
fn an_unchanged_build_answers_from_the_earlier_bundle_and_says_so() {
    let mut fake = Fake::new("unchanged");
    let built = report(&fake.run(&[]));
    let module = fs::metadata(fake.bundle().join("app_bg.wasm")).expect("module").modified().expect("time");

    // None of this is read by a build of `app`.
    append(&fake.at("w/other/src/lib.rs"), "// changed");
    write(&fake.at("w/app/target/CACHEDIR.TAG"), "");
    write(&fake.at("w/app/target/made"), "");
    write(&fake.at("w/app/.git/index"), "");
    write(&fake.at("w/app/nested/Cargo.toml"), "");
    let lib = fake.at("w/app/src/lib.rs");
    fs::write(&lib, fs::read(&lib).expect("read")).expect("the same again");
    for variable in ["CARGO_TERM_COLOR", "CARGO_REGISTRY_TOKEN", "CARGO_BUILD_JOBS", "GITHUB_RUN_ID"] {
        fake.variables.insert(variable.to_string(), "1".to_string());
    }

    let reused = fake.reuses("only what is not read changed");
    assert_eq!(reused["key"]["digest"], built["key"]["digest"]);
    assert_eq!(reused["steps"], json!([]), "no step ran");
    for same in ["wasm_bindgen", "module_bytes_before_wasm_opt", "module_bytes_after_wasm_opt"] {
        assert_eq!(reused[same], built[same], "{same}");
    }
    let sizes = |report: &Value| -> Vec<Value> {
        let files = report["files"].as_array().expect("files").iter();
        files.map(|f| json!([f["path"], f["raw_bytes"], f["gzip_bytes"], f["brotli_bytes"]])).collect()
    };
    assert_eq!(sizes(&reused), sizes(&built));
    assert_eq!(fs::metadata(fake.bundle().join("app_bg.wasm")).expect("module").modified().expect("time"), module, "left as it is");
    assert!(!fake.at("w/app/web.partial").exists(), "nothing is left beside the bundle");
    assert_eq!(fake.gits(), 0, "git is asked only if a build script names nothing and cargo goes by what git says");
    assert!(!fs::read_to_string(fake.bundle().join(RECORD)).expect("record").contains("TOKEN"), "a token's variable is not read");

    fake.flags.insert("--out", "web".to_string());
    let text = Command::new(BIN)
        .args(["build", "-p", "app", "--opt", "z", "--name", "app", "--chunk-tag", "tag", "--split", "--out", "web"])
        .current_dir(fake.at("w/app"))
        .env_clear()
        .env("PATH", format!("{}:/usr/bin:/bin", fake.at("bin").display()))
        .env("HOME", fake.at("home"))
        .env("ROOT", &fake.root)
        .envs(&fake.variables)
        .output()
        .expect("run rune-web-build");
    let text = String::from_utf8_lossy(&text.stdout).into_owned();
    assert!(text.starts_with("reused the earlier bundle of app (release) in web: nothing the build reads has changed\n"), "{text}");
}

#[test]
fn a_bundle_that_is_not_as_it_was_built_is_not_the_answer() {
    let fake = Fake::new("tampered");
    fake.builds_anew("the first build");
    let web = fake.bundle();
    let hurt: [(&str, &dyn Fn()); 8] = [
        ("a changed file", &|| append(&web.join("app_bg.wasm"), "x")),
        ("a missing copy", &|| fs::remove_file(web.join("app.js.br")).expect("remove")),
        ("a file too many", &|| write(&web.join("mine.js"), "")),
        ("a folder that says it is a cache", &|| {
            write(&web.join("x/CACHEDIR.TAG"), "");
            write(&web.join("x/y.js"), "");
        }),
        ("a folder of git's", &|| write(&web.join(".git/HEAD"), "")),
        ("another bundle in it", &|| write(&web.join("inner/.rune-web-build"), "rune-web-build 0.1.0\n")),
        ("a broken record", &|| write(&web.join(RECORD), "{")),
        ("no record", &|| fs::remove_file(web.join(RECORD)).expect("remove")),
    ];
    for (what, hurt) in hurt {
        hurt();
        fake.builds_anew(what);
        fake.reuses(what);
    }
}

/// How a build is spoiled: what is done, how, and what the report says of it.
type Case<'a> = (&'a str, &'a dyn Fn(&Fake), &'a str);

/// Whatever can't be told is never reused, and the report says why.
#[test]
fn a_build_that_cannot_be_judged_is_never_reused() {
    let mut fake = Fake::new("unknown");
    let stdout = fake.at("w/target/wasm32-unknown-unknown/release/build/dep/1/run/stdout");
    let note = fake.at("w/target/wasm32-unknown-unknown/release/app.d");
    let cases: [Case; 6] = [
        ("a script that runs every time", &|_| write(&stdout, "cargo::rerun-if-changed=never-there\n"), "never-there, which is not there"),
        ("no note of what was read", &|_| fs::remove_file(&note).expect("remove"), "left no note"),
        ("a source changed meanwhile", &|f| write(&f.at("says/build"), "echo x >> \"$ROOT/w/app/src/lib.rs\""), "changed during the build"),
        (
            "another file changed meanwhile",
            &|f| write(&f.at("says/build"), "echo x >> \"$ROOT/w/shared/included.txt\""),
            "written during the build",
        ),
        ("a toolchain without a version", &|f| write(&f.at("says/rustc"), "rustc 1.101.0-dev\nhost: here\n"), "built from source"),
        ("no metadata", &|f| write(&f.at("says/metadata"), ""), "no JSON"),
    ];
    for (what, break_it, why) in cases {
        break_it(&fake);
        for _ in 0..2 {
            let before = fake.builds();
            let report = report(&fake.run(&[]));
            assert_eq!((&report["reused"], &report["key"]["digest"]), (&json!(false), &Value::Null), "{what}");
            assert!(report["key"]["why"].as_str().is_some_and(|w| w.contains(why)), "{what}: {}", report["key"]);
            assert_eq!(fake.builds(), before + 1, "{what}");
            assert!(!fake.bundle().join(RECORD).exists(), "{what}");
        }
        write(&fake.at("says/build"), "");
        write(&fake.at("says/rustc"), "rustc 1.100.1\nhost: here\n");
        fake.targets("target");
    }
    fake.variables.clear();
    fake.builds_anew("everything known again");
    fake.reuses("everything known again");
}

/// The module can have what was there for a while, though each hash is the same before and after the build.
#[test]
fn what_changes_during_the_build_and_is_changed_back_is_not_reused() {
    let fake = Fake::new("changed-back");
    let shared = fake.at("w/shared");
    write(&shared.join("v1/text.txt"), "1");
    write(&shared.join("v2/text.txt"), "2");
    relink(&shared.join("now"), "v1");
    let release = fake.at("w/target/wasm32-unknown-unknown/release");
    let note = format!(
        "{}: app/src/lib.rs app/src/../../shared/now/text.txt app/src/../../target/assets/now/a.txt\n",
        release.join("app.wasm").display()
    );
    write(&release.join("app.d"), &note);
    // A package of the workspace that is a link, and a link in the target folder that no build made.
    fs::rename(fake.at("w/quiet"), fake.at("w/quiet1")).expect("move");
    copy(&fake.at("w/quiet1"), &fake.at("w/quiet2"));
    relink(&fake.at("w/quiet"), "quiet1");
    write(&fake.at("w/target/assets/v1/a.txt"), "1");
    write(&fake.at("w/target/assets/v2/a.txt"), "2");
    relink(&fake.at("w/target/assets/now"), "v1");
    fake.builds_anew("the first build");
    fake.reuses("nothing changed");

    let edit = |file: &str| format!("was=$(cat \"$ROOT/{file}\"); echo x >> \"$ROOT/{file}\"; printf '%s\\n' \"$was\" > \"$ROOT/{file}\"");
    let lead = |link: &str, to: &str, back: &str| format!("ln -sfn {to} \"$ROOT/{link}\"; ln -sfn {back} \"$ROOT/{link}\"");
    write(&fake.at("w/app/src/lib.rs"), "// 1\n");
    for (what, meanwhile, why) in [
        ("a source", edit("w/app/src/lib.rs"), "app/src/lib.rs was written during the build"),
        ("a config file", edit("w/.cargo/config.toml"), "config.toml was written during the build"),
        ("a program", edit("bin/wasm-bindgen"), "wasm-bindgen was written during the build"),
        ("a link in a package", lead("w/app/src/linked.rs", "../Cargo.toml", "lib.rs"), "linked.rs was made during the build"),
        ("a link on the way to a file", lead("w/shared/now", "v2", "v1"), "shared/now was made during the build"),
        ("a package's folder", lead("w/quiet", "quiet2", "quiet1"), "w/quiet was made during the build"),
        ("a link in the target folder", lead("w/target/assets/now", "v2", "v1"), "assets/now was made during the build"),
    ] {
        write(&fake.at("says/build"), &meanwhile);
        // The first of these runs has a new source; in the others nothing but the record is missing.
        let report = report(&fake.run(&[]));
        assert_eq!((&report["reused"], &report["key"]["digest"]), (&json!(false), &Value::Null), "{what}: {}", report["key"]);
        assert!(report["key"]["why"].as_str().is_some_and(|w| w.contains(why)), "{what}: {}", report["key"]);
    }
    write(&fake.at("says/build"), "");
    fake.builds_anew("nothing changes meanwhile");
    fake.reuses("nothing changes meanwhile");
}

#[test]
fn a_reused_bundle_is_held_against_the_budget_of_this_run() {
    let fake = Fake::new("budget");
    fake.builds_anew("the first build");
    let budget = |raw: u64| {
        let limit = json!({ "files": [{ "path": "app_bg.wasm", "raw_bytes": raw, "gzip_bytes": 1000, "brotli_bytes": 1000 }] });
        write(&fake.at("budget.json"), &limit.to_string());
        fake.run(&["--budget", "../../budget.json"])
    };
    let within = report(&budget(1000));
    assert_eq!((&within["reused"], &within["budget"]["files_checked"]), (&json!(true), &json!(1)));
    let over = budget(1);
    assert_eq!(over.status.code(), Some(16), "{}", String::from_utf8_lossy(&over.stderr));
    assert_eq!(fake.builds(), 1, "the sizes are known without a build");
    assert!(!fake.bundle().exists() && !fake.at("w/app/web.partial").exists(), "over the budget there is no bundle");
}

// With the real programs.

/// What `strace` saw: each file that was opened or run, and is still there.
#[cfg(target_os = "linux")]
fn opened(trace: &str) -> BTreeSet<PathBuf> {
    let mut files = BTreeSet::new();
    for line in trace.lines() {
        // With `-y`: `openat(AT_FDCWD</w>, "a", O_RDONLY) = 3</w/a>`. A call that another process interrupts ends on a line
        // of its own, `<... openat resumed>) = 3</w/a>`. A program is in the first line's quotes.
        let path = if line.contains("execve(") {
            line.split('"').nth(1)
        } else {
            line.rsplit_once(" = ").and_then(|(_, fd)| fd.split_once('<')?.1.trim_end().strip_suffix('>'))
        };
        files.extend(path.and_then(|p| fs::canonicalize(p).ok()).filter(|p| p.is_file()));
    }
    files
}

/// The files of `opened` that nothing in the key stands for. `made` are the folders that were empty before the build.
#[cfg(target_os = "linux")]
fn not_covered(opened: &BTreeSet<PathBuf>, inputs: &BTreeSet<String>, made: &[PathBuf], lock: &str) -> Vec<PathBuf> {
    let real = |path: PathBuf| fs::canonicalize(&path).unwrap_or(path);
    let home = |variable: &str, folder: &str| {
        real(std::env::var_os(variable).map_or_else(|| PathBuf::from(std::env::var_os("HOME").expect("HOME")).join(folder), PathBuf::from))
    };
    let (cargo, rustup) = (home("CARGO_HOME", ".cargo"), home("RUSTUP_HOME", ".rustup"));
    let sysroot = Command::new("rustc").args(["--print", "sysroot"]).output().expect("rustc").stdout;
    let sysroot = real(PathBuf::from(String::from_utf8(sysroot).expect("UTF-8").trim()));
    let program = |name: &str| {
        let path = std::env::split_paths(&std::env::var_os("PATH").expect("PATH")).map(|d| d.join(name)).find(|p| p.is_file());
        inputs.contains(&format!("program {name}")).then(|| real(path.expect("on PATH")))
    };
    let programs: Vec<PathBuf> = ["cargo", "rustc", "wasm-bindgen", "wasm-opt"].into_iter().filter_map(program).collect();
    // `name-1.2.3`, the folder of a crate that the lockfile pins by checksum.
    let locked: BTreeSet<String> = lock
        .split("[[package]]")
        .filter(|p| p.contains("checksum = "))
        .map(|p| {
            let value = |key: &str| p.lines().find_map(|l| l.strip_prefix(key)).expect("in every package").trim_matches('"').to_string();
            format!("{}-{}", value("name = "), value("version = "))
        })
        .collect();
    let repository_git = Path::new(env!("CARGO_MANIFEST_DIR")).join(".git");
    let git_settings = [".gitconfig", ".config/git/config", ".config/git/ignore"].map(|f| real(home("HOME", "").join(f)));
    let covered = |file: &Path| {
        let under = |dir: &Path| file.starts_with(dir);
        if inputs.contains(&format!("file {}", file.display())) || made.iter().any(|d| under(d)) {
            return true;
        }
        if file.ancestors().any(|d| inputs.contains(&format!("tree {}", d.display()))) {
            return true;
        }
        // For a package with a build script, cargo asks git which files are the package's, only to tell whether the script
        // has to run again. All of the package's folder is in the key, whatever git says.
        if under(&repository_git) || git_settings.contains(&file.to_path_buf()) {
            return true;
        }
        // The versions cargo and rustc say stand for the toolchain and for rustup, which picks it.
        if programs.iter().any(|p| p == file) || file == Path::new(BIN) || under(&sysroot) || under(&rustup) {
            return true;
        }
        if let Ok(of_cargo) = file.strip_prefix(&cargo) {
            let mut parts = of_cargo.components().map(|c| c.as_os_str().to_string_lossy());
            return match (parts.next().as_deref(), parts.next().as_deref()) {
                // Its downloads: `registry/src/<index>/<name-version>/...` is what gets compiled.
                (Some("registry"), Some("src")) => parts.nth(1).is_some_and(|name| locked.contains(&*name)),
                // The index, the archives, and cargo's own notes on when each was last used.
                (Some("registry"), _) => true,
                (Some(name), None) => name.starts_with(".package-cache") || name.starts_with(".global-cache"),
                _ => false,
            };
        }
        // The system's release and its compiler's version stand for these.
        let system = ["/usr", "/lib", "/lib64", "/bin", "/etc", "/proc", "/sys", "/dev"];
        inputs.contains("system") && system.iter().any(|d| under(Path::new(d)))
    };
    opened.iter().filter(|f| !covered(f)).cloned().collect()
}

/// The audit: a real build under `strace`, from nothing, and every file it opened is in its key. It fails, not
/// skips, where `strace`, `wasm-bindgen` or `wasm-opt` is missing: CI installs them.
#[cfg(target_os = "linux")]
#[test]
fn every_file_a_real_build_opens_is_in_the_key() {
    let root = scratch("audit");
    let w = root.join("w");
    copy(&Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/reach"), &w);
    // What `libgpu`'s build script reads through a link to a folder.
    symlink("../../shared/linked", w.join("outside/libgpu/linked")).expect("link");
    let made = ["target", "bundle", "tmp"].map(|d| root.join(d));
    fs::create_dir(&made[2]).expect("make tmp");
    let fetched = Command::new("cargo").args(["fetch", "--locked"]).current_dir(&w).output().expect("run cargo fetch");
    assert!(fetched.status.success(), "{}", String::from_utf8_lossy(&fetched.stderr));
    let trace = root.join("trace");
    let run = |strace: bool| {
        let mut cmd = Command::new(if strace { "strace" } else { BIN });
        if strace {
            cmd.args(["-f", "-y", "-qq", "-s", "4096", "-e", "trace=open,openat,openat2,execve", "-e", "signal=none", "-o"])
                .arg(&trace)
                .arg(BIN);
        }
        cmd.args(["build", "-p", "app", "--features", "gpu", "--opt", "z", "--json", "--out"])
            .arg(&made[1])
            .current_dir(&w)
            .env("CARGO_TARGET_DIR", &made[0])
            .env("TMPDIR", &made[2])
            // What it needs is there, so it reads no certificates and no index.
            .env("CARGO_NET_OFFLINE", "true");
        for certificates in ["CARGO_HTTP_CAINFO", "SSL_CERT_FILE", "SSL_CERT_DIR"] {
            cmd.env_remove(certificates);
        }
        report(&cmd.output().expect("run rune-web-build (under strace)"))
    };

    let built = run(true);
    assert!(built["key"]["digest"].is_string(), "{}", built["key"]);
    let opened = opened(&fs::read_to_string(&trace).expect("trace"));
    let (names, lock) = (inputs(&made[1]), fs::read_to_string(w.join("Cargo.lock")).expect("lock"));
    assert_eq!(not_covered(&opened, &names, &made, &lock), Vec::<PathBuf>::new(), "opened by the build and not in its key");

    // That the audit can find something: without its name in the key, each of these is reported.
    for file in [
        "Cargo.lock",
        ".cargo/config.toml",
        "app/src/lib.rs",
        "app/src/words.txt",
        "dep/build.rs",
        "shared/included.txt",
        "shared/listed.txt",
        "shared/linked/deep.txt",
        "outside/Cargo.toml",
        "outside/libgpu/Cargo.toml",
        "outside/libgpu/data.txt",
    ] {
        let file = w.join(file);
        let mut without = names.clone();
        assert!(without.remove(&format!("file {}", file.display())), "{} is not in the key", file.display());
        assert_eq!(not_covered(&opened, &without, &made, &lock), [file]);
    }
    assert!(names.contains(&format!("tree {}", w.join("shared/watched").display())));

    // The same with real notes of cargo's: nothing changed, then what `app` doesn't read, then what it does.
    assert_eq!(run(false)["reused"], true);
    append(&w.join("other/src/lib.rs"), "// changed\n");
    let reused = run(false);
    assert_eq!((&reused["reused"], &reused["key"]["digest"]), (&json!(true), &built["key"]["digest"]));
    append(&w.join("shared/watched/one.txt"), "changed");
    let rebuilt = run(false);
    assert_eq!(rebuilt["reused"], false);
    assert!(rebuilt["key"]["why"].as_str().is_some_and(|why| why.contains("shared/watched")), "{}", rebuilt["key"]);
}
