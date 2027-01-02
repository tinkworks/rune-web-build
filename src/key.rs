//! The key of a build: a SHA-256 of each thing the build reads, by name. Two builds with the same names and hashes
//! give the same bundle, so the earlier one is the answer ([`crate::reuse`]).
//!
//! It is read before cargo starts and holds:
//!
//! - every file in the folder of each path package that the package reaches ([`walk`] says which folders inside are
//!   left out), and `Cargo.lock`, which pins every package that cargo fetched by checksum or commit;
//! - the manifest of every package at a path or vendored that cargo knows here, also of those that only tests or other
//!   systems need, and the manifests they can inherit from: with resolver 1, they choose features of packages that are built;
//! - cargo's config files, the toolchain file, and each file that one of them or a variable names;
//! - what `cargo -vV` and `rustc -vV` say, and for `wasm-bindgen`, `wasm-opt`, `rune` and this tool the program's bytes;
//! - the flags of this tool that change the bundle, and the variables that cargo, rustc and these programs read;
//! - the system's release and its C compiler, which links build scripts and macros;
//! - the current folder: with resolver 1, cargo gives the flags on features to the package it is in, not to the one in `-p`.
//!
//! What a package reads outside of that is known only once cargo ran: [`crate::track`]. The test
//! `every_file_a_real_build_opens_is_in_the_key` holds this list against what a real build opens.
//!
//! Whatever can't be told is an error with the reason: such a build is made as usual and never reused.

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::ffi::OsStr;
use std::fs;
use std::io::ErrorKind;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::build::is_package;
use crate::bundle;
use crate::split::hex;

/// The name of each input, and the SHA-256 of what it is.
pub(crate) type Inputs = BTreeMap<String, String>;

/// How the names start.
pub(crate) const FILE: &str = "file ";
pub(crate) const TREE: &str = "tree ";
pub(crate) const VARIABLE: &str = "variable ";
pub(crate) const PLACE: &str = "place ";
/// With a package's folder: what is in the folders that [`As::Package`] leaves out there and cargo doesn't.
pub(crate) const LEFT_OUT: &str = "left-out ";
pub(crate) const LINK: &str = "link ";
/// In a [`TREE`] and in [`LEFT_OUT`] only: what is there and is neither a file nor a link.
pub(crate) const ENTRY: &str = "entry ";

/// Variables with these at the start can change what cargo and the other programs write.
const READ: [&str; 9] =
    ["CARGO", "__CARGO", "RUSTC", "RUSTFLAGS", "RUSTUP_TOOLCHAIN", "WASM_BINDGEN_", "BINARYEN_", "RUNE_", "SOURCE_DATE_EPOCH"];
/// These can't: they are how cargo prints, downloads and shares the machine. The registries' hold tokens.
const NOT_READ: [&str; 8] = [
    "CARGO_TERM_",
    "CARGO_NET_",
    "CARGO_HTTP_",
    "CARGO_REGISTRY_",
    "CARGO_REGISTRIES_",
    "CARGO_LOG",
    "CARGO_MAKEFLAGS",
    "CARGO_BUILD_JOBS",
];

/// What the key is asked for.
pub(crate) struct Ask<'a> {
    pub(crate) package: &'a str,
    pub(crate) features: Option<&'a str>,
    /// Each flag of the build and its value.
    pub(crate) flags: Vec<(&'static str, String)>,
    /// The programs the build runs after cargo.
    pub(crate) programs: Vec<&'static str>,
    /// The folders this build writes to: the bundle's, and the one it works in.
    pub(crate) own: [PathBuf; 2],
}

/// The inputs known before cargo runs, and where things are.
pub(crate) struct Key {
    pub(crate) inputs: Inputs,
    pub(crate) workspace: PathBuf,
    pub(crate) cargo_home: PathBuf,
    /// The programs the build runs after cargo.
    pub(crate) programs: Vec<PathBuf>,
    /// The folder of each package, by its id.
    pub(crate) packages: BTreeMap<String, PathBuf>,
    /// By the folder of each path package that is built: what [`walk`] left out there.
    pub(crate) left_out: BTreeMap<PathBuf, LeftOut>,
    pub(crate) written: Written,
}

/// The folders that a [`walk`] left out.
#[derive(Default, PartialEq, Eq)]
pub(crate) struct LeftOut {
    /// Those a build made.
    made: BTreeSet<PathBuf>,
    /// `.git`, and those that are packages. In some of them cargo looks: [`Key::looked_at`].
    passed_over: BTreeSet<PathBuf>,
}

/// The folders a build writes to.
#[derive(Default)]
pub(crate) struct Written {
    /// Cargo's target folder, and the one for what it needs on the way, which is the same if nobody set it apart. Then the
    /// real path of each, if there is a link in it.
    pub(crate) cargo: Vec<PathBuf>,
    /// This build's own: the bundle's, and the one it works in. Both are gone or new when cargo starts.
    pub(crate) own: Vec<PathBuf>,
}

pub(crate) fn sha256(bytes: impl AsRef<[u8]>) -> String {
    hex(&Sha256::digest(bytes))
}

/// One hash of all `inputs`. Each part has its length before it, so no two lists read the same.
pub(crate) fn digest<'a>(inputs: impl IntoIterator<Item = (&'a String, &'a String)>) -> String {
    let mut all = Sha256::new();
    for part in inputs.into_iter().flat_map(|(name, hash)| [name, hash]) {
        all.update((part.len() as u64).to_le_bytes());
        all.update(part);
    }
    hex(&all.finalize())
}

/// `path` as part of a name. Two paths must not get one name, so one that is no UTF-8 is an error.
pub(crate) fn text(path: &Path) -> Result<&str, String> {
    path.to_str().ok_or_else(|| format!("the path {} is not UTF-8", path.display()))
}

fn cannot(what: &Path, e: &std::io::Error) -> String {
    format!("cannot read {}: {e}", what.display())
}

pub(crate) fn add_file(path: &Path, inputs: &mut Inputs) -> Result<(), String> {
    let name = format!("{FILE}{}", text(path)?);
    if let Entry::Vacant(new) = inputs.entry(name) {
        new.insert(sha256(fs::read(path).map_err(|e| cannot(path, &e))?));
    }
    Ok(())
}

/// The value of the variable `name`; one that is not set differs from an empty one.
pub(crate) fn add_variable(name: &str, inputs: &mut Inputs) {
    let value = env::var_os(name).map_or_else(|| b"unset".to_vec(), |v| [b"=", v.as_encoded_bytes()].concat());
    inputs.insert(format!("{VARIABLE}{name}"), sha256(value));
}

/// What a folder is walked as, which decides what in it is left out.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum As {
    /// Without what any build writes (cargo's folders, and bundles of this tool), `.git`, and other packages inside this
    /// one; those the build reaches are added on their own. A file in one of these that rustc read, or that a build
    /// script names, is found by [`crate::track`]. If a build script names nothing, cargo looks at the package's whole
    /// folder, also at what builds wrote there or where a link leads: [`walk`] returns what it left out, and `track` adds
    /// what cargo looks at ([`Key::looked_at`]).
    Package,
    /// Every file: in a finished bundle there is nothing that the build didn't put there.
    Bundle,
    /// A folder that a build script watches. Cargo looks at all of it, so only this build's own folders are left out, and
    /// a folder counts even when it is empty. Cargo's target folder in it is an error: nobody can tell what in there is
    /// an input.
    Watched,
}

/// Adds every file under `dir`, but for this build's own folders and those that `walked` leaves out.
///
/// Cargo follows links to folders, and so does this. What is behind one is named by its real path, so that it doesn't
/// matter which of several links is met first.
///
/// Returns the folders it left out, but for this build's own.
pub(crate) fn walk(dir: &Path, walked: As, written: &Written, inputs: &mut Inputs) -> Result<LeftOut, String> {
    // Cargo passes over a folder with this name in a package's. Not over a link, if the package is in git and it isn't ignored.
    let mut met = Met { target: dir.join("target"), ..Met::default() };
    walk_new(dir, walked, written, &mut met, inputs)?;
    Ok(met.left_out)
}

/// The folders that a [`walk`] met.
#[derive(Default)]
struct Met {
    /// Those a link led to: links can go round in a circle.
    linked: BTreeSet<PathBuf>,
    left_out: LeftOut,
    /// The package's own target folder, if it has one.
    target: PathBuf,
}

fn walk_new(dir: &Path, walked: As, written: &Written, met: &mut Met, inputs: &mut Inputs) -> Result<(), String> {
    let is_cargos = |path: &Path| written.cargo.iter().any(|w| w == path);
    if walked == As::Watched && is_cargos(dir) {
        return Err(format!("for a build script, cargo looks at all of {}, which each build changes", dir.display()));
    }
    let target = met.target.clone();
    // Never an input here, whatever a build script says.
    let is_own = |path: &Path| {
        written.own.iter().any(|w| w == path) || (walked == As::Package && path == target && is_cargos(path) && !path.is_symlink())
    };
    let is_passed_over =
        |path: &Path| walked == As::Package && (path.file_name().is_some_and(|name| name == ".git") || path.join("Cargo.toml").exists());
    // A link can lead right into the middle of a build's output.
    let leads_into = |path: &Path, folders: &[PathBuf]| folders.iter().any(|w| path.starts_with(w) && !dir.starts_with(w));
    let is_made = |path: &Path| {
        walked == As::Package
            && (path.join("CACHEDIR.TAG").exists() || bundle::is_ours(path) || is_cargos(path) || leads_into(path, &written.cargo))
    };
    for entry in fs::read_dir(dir).map_err(|e| cannot(dir, &e))? {
        let entry = entry.map_err(|e| cannot(dir, &e))?;
        let path = entry.path();
        let kind = entry.file_type().map_err(|e| cannot(&path, &e))?;
        if kind.is_symlink() {
            let target = fs::read_link(&path).map_err(|e| cannot(&path, &e))?;
            // The next link of a chain can lead elsewhere while this one stays: where it ends counts too.
            let end = real(&path)?;
            let ends = [Some(&target), end.as_ref()].map(|p| p.map_or_else(String::new, |p| sha256(p.as_os_str().as_encoded_bytes())));
            inputs.insert(format!("{LINK}{}", text(&path)?), sha256(ends.concat()));
            if path.is_file() {
                add_file(&path, inputs)?;
            } else if let Some(end) = end.filter(|end| end.is_dir() && !is_own(&path) && !is_own(end) && !leads_into(end, &written.own)) {
                if is_passed_over(&path) || is_passed_over(&end) {
                    met.left_out.passed_over.insert(end);
                } else if is_made(&end) {
                    met.left_out.made.insert(end);
                } else if met.linked.insert(end.clone()) {
                    if walked == As::Watched {
                        inputs.insert(format!("{ENTRY}{}", text(&end)?), sha256(""));
                    }
                    walk_new(&end, walked, written, met, inputs)?;
                }
            }
        } else if kind.is_file() {
            add_file(&path, inputs)?;
        } else if is_own(&path) {
            // Left out, and nothing to tell of.
        } else if is_passed_over(&path) {
            met.left_out.passed_over.insert(path);
        } else if is_made(&path) {
            met.left_out.made.insert(path);
        } else {
            if walked == As::Watched {
                inputs.insert(format!("{ENTRY}{}", text(&path)?), sha256(""));
            }
            if kind.is_dir() {
                walk_new(&path, walked, written, met, inputs)?;
            }
        }
    }
    Ok(())
}

/// Everything in `folders`, each walked [`As::Watched`], and their own names.
pub(crate) fn watched<'a>(folders: impl IntoIterator<Item = &'a PathBuf>, written: &Written) -> Result<Inputs, String> {
    let mut inputs = Inputs::new();
    for folder in folders {
        inputs.insert(format!("{ENTRY}{}", text(folder)?), sha256(""));
        walk(folder, As::Watched, written, &mut inputs)?;
    }
    Ok(inputs)
}

/// What `git ls-files` with `args` lists in the folder `dir`. `None` if that is in no work tree: then git doesn't run.
fn git_lists(dir: &Path, args: &[&str]) -> Result<Option<BTreeSet<PathBuf>>, String> {
    let real = fs::canonicalize(dir).map_err(|e| cannot(dir, &e))?;
    if !dir.ancestors().chain(real.ancestors()).any(|above| above.join(".git").exists()) {
        return Ok(None);
    }
    let failed = |why: String| format!("git can't say which files in {} cargo looks at for a build script: {why}", dir.display());
    let mut git = Command::new("git");
    // Cargo finds the repository by the folder alone, and so does this: a git hook has these set.
    for variable in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_COMMON_DIR"] {
        git.env_remove(variable);
    }
    git.arg("-C").arg(dir).args(["-c", "core.fsmonitor=false", "ls-files", "-z"]).args(args);
    let out = git.stdin(Stdio::null()).output().map_err(|e| failed(e.to_string()))?;
    if !out.status.success() {
        return Err(failed(String::from_utf8_lossy(&out.stderr).trim().to_string()));
    }
    let names = out.stdout.split(|byte| *byte == 0).filter(|name| !name.is_empty());
    Ok(Some(names.map(|name| dir.join(OsStr::from_bytes(name))).collect()))
}

/// Adds the path that `path` leads to, for one written with links or `..`: it can lead elsewhere while the file it led
/// to stays as it is.
pub(crate) fn add_place(path: &Path, inputs: &mut Inputs) -> Result<(), String> {
    let end = real(path)?.ok_or_else(|| format!("{} is not there", path.display()))?;
    if end != path {
        inputs.insert(format!("{PLACE}{}", text(path)?), sha256(end.as_os_str().as_encoded_bytes()));
    }
    Ok(())
}

/// Adds the manifests that the package with `manifest` can inherit from (`edition.workspace = true`). Its workspace is
/// that of a folder above it, or the one it names (`workspace = "../root"`): each string in the manifest that names a
/// folder with a manifest is taken for that.
fn add_workspace(manifest: &Path, inputs: &mut Inputs) -> Result<(), String> {
    let dir = manifest.parent().unwrap_or(manifest);
    let says = fs::read_to_string(manifest).map_err(|e| cannot(manifest, &e))?;
    let named = says.split(['"', '\'']).filter(|word| !word.contains('\n')).map(|word| dir.join(word));
    for folder in dir.ancestors().map(Path::to_path_buf).chain(named) {
        let above = folder.join("Cargo.toml");
        if above.is_file() {
            add_file(&above, inputs)?;
        }
    }
    Ok(())
}

/// The file a shell would run for `program`.
fn on_path(program: &str) -> Option<PathBuf> {
    env::split_paths(&env::var_os("PATH")?).map(|dir| dir.join(program)).find(|p| p.is_file())
}

/// What `program -vV` prints: its version, commit and host.
fn version(program: &OsStr) -> Result<String, String> {
    let name = program.display();
    let out = Command::new(program).arg("-vV").stdin(Stdio::null()).output().map_err(|e| format!("{name} -vV could not run: {e}"))?;
    let says = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if !out.status.success() || says.is_empty() {
        return Err(format!("{name} -vV didn't say its version"));
    }
    if says.lines().next().is_some_and(|line| line.contains("-dev")) {
        return Err(format!("{name} is a toolchain built from source, whose version doesn't tell what it is"));
    }
    Ok(says)
}

/// Adds each file that `words` name: a path from one of `bases`, or a program on `PATH`. So a wrapper, a linker or
/// an included config file is in the key without a list of the settings that can name one.
fn add_named<'a>(words: impl Iterator<Item = &'a str>, bases: &[&Path], inputs: &mut Inputs) -> Result<Vec<PathBuf>, String> {
    let mut found = Vec::new();
    for word in words.filter(|w| !w.is_empty()) {
        let there: Vec<PathBuf> = bases.iter().map(|base| base.join(word)).filter(|p| p.is_file()).collect();
        let program = if word.contains('/') { None } else { on_path(word) };
        for path in there.into_iter().chain(program) {
            add_file(&path, inputs)?;
            found.push(path);
        }
    }
    Ok(found)
}

/// Adds the config file `path`, if there is one, and what the strings in it name; other config files it includes too.
fn add_config(path: &Path, inputs: &mut Inputs) -> Result<(), String> {
    if !path.is_file() || inputs.contains_key(&format!("{FILE}{}", text(path)?)) {
        return Ok(());
    }
    add_file(path, inputs)?;
    let config = fs::read_to_string(path).map_err(|e| cannot(path, &e))?;
    let folder = path.parent().unwrap_or(path);
    // An included file is found from the config's folder, a program from the folder above that.
    let bases = [folder, folder.parent().unwrap_or(folder)];
    let mut included = Inputs::new();
    for file in add_named(config.split(['"', '\'']), &bases, &mut included)? {
        if file.extension().is_some_and(|e| e == "toml") {
            add_config(&file, inputs)?;
        }
    }
    inputs.append(&mut included);
    Ok(())
}

/// Adds the files that cargo and rustup look for in the current folder and each one above it.
fn add_settings(cargo_home: &Path, inputs: &mut Inputs) -> Result<(), String> {
    let here = env::current_dir().map_err(|e| format!("cannot find the current folder: {e}"))?;
    for dir in here.ancestors() {
        for name in ["rust-toolchain", "rust-toolchain.toml"] {
            let path = dir.join(name);
            if path.is_file() {
                add_file(&path, inputs)?;
            }
        }
    }
    for dir in here.ancestors().map(|dir| dir.join(".cargo")).chain([cargo_home.to_path_buf()]) {
        for name in ["config", "config.toml"] {
            add_config(&dir.join(name), inputs)?;
        }
    }
    Ok(())
}

fn add_environment(inputs: &mut Inputs) -> Result<(), String> {
    let here = env::current_dir().map_err(|e| format!("cannot find the current folder: {e}"))?;
    let starts = |name: &str, with: &[&str]| with.iter().any(|w| name.starts_with(w));
    for (name, value) in env::vars_os() {
        let Some(name) = name.to_str() else { continue };
        if starts(name, &READ) && !starts(name, &NOT_READ) {
            add_variable(name, inputs);
            let value = value.to_string_lossy();
            add_named(value.split([' ', '\x1f', '=', ',']), &[&here], inputs)?;
        }
    }
    Ok(())
}

/// The ids of the packages that `root` reaches, itself included, but for those only its tests need.
fn reach<'a>(metadata: &'a Value, root: &'a str) -> BTreeSet<&'a str> {
    let nodes: BTreeMap<&str, &Value> =
        metadata["resolve"]["nodes"].as_array().into_iter().flatten().filter_map(|n| Some((n["id"].as_str()?, n))).collect();
    let mut found = BTreeSet::new();
    let mut next = vec![root];
    while let Some(id) = next.pop() {
        if found.insert(id) {
            let deps = nodes.get(id).and_then(|n| n["deps"].as_array()).into_iter().flatten();
            let built = deps.filter(|d| !d["dep_kinds"].as_array().is_some_and(|k| !k.is_empty() && k.iter().all(|k| k["kind"] == "dev")));
            next.extend(built.filter_map(|d| d["pkg"].as_str()));
        }
    }
    found
}

/// What cargo knows of the workspace, for every system: with resolver 1, a dependency for another one chooses features
/// too. Without the build's `features` the packages that only they bring in would be missing. The default ones are
/// always on here: a package too many does no harm.
fn metadata(features: Option<&str>) -> Result<Value, String> {
    let out = Command::new("cargo")
        .args(["metadata", "--locked", "--format-version", "1"])
        .args(features.into_iter().flat_map(|features| ["--features", features]))
        .stdin(Stdio::null())
        .stderr(Stdio::inherit())
        .output()
        .map_err(|e| format!("cannot run cargo metadata: {e}"))?;
    if !out.status.success() {
        return Err(format!("cargo metadata failed ({})", out.status));
    }
    serde_json::from_slice(&out.stdout).map_err(|e| format!("cargo metadata wrote no JSON: {e}"))
}

impl Key {
    pub(crate) fn read(ask: &Ask) -> Result<Self, String> {
        let mut inputs = Inputs::new();
        for (flag, value) in &ask.flags {
            inputs.insert(format!("flag {flag}"), sha256(value));
        }
        let me = env::current_exe().map_err(|e| format!("cannot find this program: {e}"))?;
        inputs.insert("program rune-web-build".to_string(), sha256(fs::read(&me).map_err(|e| cannot(&me, &e))?));
        let mut programs = Vec::new();
        for program in &ask.programs {
            let path = on_path(program).ok_or_else(|| format!("{program} is not on PATH"))?;
            // Both: the program on `PATH` can be a small one that picks the real one.
            let says = Command::new(&path).arg("--version").stdin(Stdio::null()).output().map_err(|e| cannot(&path, &e))?;
            let bytes = fs::read(&path).map_err(|e| cannot(&path, &e))?;
            inputs.insert(format!("program {program}"), sha256([&says.stdout[..], &bytes].concat()));
            programs.push(path);
        }
        let rustc = version(&env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()))?;
        inputs.insert("program cargo".to_string(), sha256(version(OsStr::new("cargo"))?));
        inputs.insert("program rustc".to_string(), sha256(&rustc));
        let compiler = Command::new("cc").arg("--version").stdin(Stdio::null()).output().map_or_default(|o| o.stdout);
        let release = fs::read("/etc/os-release").unwrap_or_default();
        inputs.insert("system".to_string(), sha256([sha256(release), sha256(compiler)].concat()));

        // It is in the module: a panic says the path of the crate's source.
        let cargo_home = env::var_os("CARGO_HOME")
            .map(PathBuf::from)
            .or_else(|| Some(PathBuf::from(env::var_os("HOME")?).join(".cargo")))
            .ok_or("neither CARGO_HOME nor HOME is set")?;
        inputs.insert("folder of cargo".to_string(), sha256(cargo_home.as_os_str().as_encoded_bytes()));
        let here = env::current_dir().map_err(|e| format!("cannot find the current folder: {e}"))?;
        inputs.insert("folder it is run from".to_string(), sha256(here.as_os_str().as_encoded_bytes()));
        add_settings(&cargo_home, &mut inputs)?;
        add_environment(&mut inputs)?;

        let metadata = metadata(ask.features)?;
        let folder = |key: &str| metadata[key].as_str().map(PathBuf::from).ok_or_else(|| format!("cargo metadata has no {key}"));
        let workspace = folder("workspace_root")?;
        let target = folder("target_directory")?;
        // Older cargos have only the one.
        let build = folder("build_directory").unwrap_or_else(|_| target.clone());
        // `OUT_DIR` is under it, and a package can put that into the module.
        inputs.insert("folder of the build".to_string(), sha256(build.as_os_str().as_encoded_bytes()));
        let mut cargo = vec![target, build];
        for folder in cargo.clone() {
            cargo.extend(real(&folder)?.filter(|real| *real != folder));
        }
        let written = Written { cargo, own: ask.own.iter().map(|own| place_of(own)).collect::<Result<_, _>>()? };
        add_file(&workspace.join("Cargo.lock"), &mut inputs)?;
        add_file(&workspace.join("Cargo.toml"), &mut inputs)?;

        let all: Vec<&Value> = metadata["packages"].as_array().into_iter().flatten().collect();
        let asked: Vec<&str> = all.iter().filter_map(|p| p["id"].as_str()).filter(|id| is_package(id, ask.package)).collect();
        let [root] = asked.as_slice() else {
            return Err(format!("cargo metadata has {} packages that are {}", asked.len(), ask.package));
        };
        let reached = reach(&metadata, root);
        let (mut packages, mut left_out) = (BTreeMap::new(), BTreeMap::new());
        // What cargo fetched itself is as `Cargo.lock` pins it. A package from a folder (`cargo vendor`) has a source too,
        // but files edited there don't change the lockfile.
        let fetched: Vec<PathBuf> =
            ["registry", "git"].iter().filter_map(|dir| real(&cargo_home.join(dir)).transpose()).collect::<Result<_, _>>()?;
        for package in all {
            let (Some(id), Some(manifest)) = (package["id"].as_str(), package["manifest_path"].as_str()) else {
                return Err("cargo metadata has a package without an id or a manifest".to_string());
            };
            let manifest = Path::new(manifest);
            let dir = manifest.parent().unwrap_or(manifest);
            let is_path = package["source"].is_null();
            if is_path || !real(manifest)?.is_some_and(|manifest| fetched.iter().any(|dir| manifest.starts_with(dir))) {
                // Whatever is built: with resolver 1, the features that a dependency of tests or for another system asks for
                // are on in the build too.
                add_file(manifest, &mut inputs)?;
                add_workspace(manifest, &mut inputs)?;
            }
            if is_path && reached.contains(id) {
                left_out.insert(dir.to_path_buf(), walk(dir, As::Package, &written, &mut inputs)?);
            }
            packages.insert(id.to_string(), dir.to_path_buf());
        }
        Ok(Self { inputs, workspace, cargo_home, programs, packages, left_out, written })
    }

    /// Everything in the folders `left_out` of the package in `package` that cargo looks at if its build script names
    /// nothing. Cargo goes by what git lists there, if git tracks the package. Git is asked only if something was left out
    /// that depends on it.
    pub(crate) fn looked_at(&self, package: &Path, left_out: &LeftOut) -> Result<Inputs, String> {
        let target = package.join("target");
        if self.written.cargo.contains(&target) && git_lists(package, &["--cached", "--", "target"])?.is_some_and(|files| !files.is_empty())
        {
            return Err(format!("git tracks files in {}, and for a build script cargo looks at them there", target.display()));
        }
        let mut folders = left_out.made.clone();
        let (git, packages): (Vec<_>, Vec<_>) = left_out.passed_over.iter().partition(|folder| folder.ends_with(".git"));
        // With an `include` in the manifest, cargo looks at all files it names, also in there.
        if !git.is_empty() && fs::read_to_string(package.join("Cargo.toml")).map_err(|e| cannot(package, &e))?.contains("include") {
            folders.extend(git.into_iter().cloned());
        }
        // A folder is a package of its own for cargo only if git lists its manifest.
        let listed = ["--cached", "--others", "--exclude-standard", "--", ":(glob)**/Cargo.toml"];
        if !packages.is_empty()
            && let Some(listed) = git_lists(package, &listed)?
        {
            folders.extend(packages.into_iter().filter(|folder| !listed.contains(&folder.join("Cargo.toml"))).cloned());
        }
        watched(&folders, &self.written)
    }

    /// The hash now of `name`, an input that [`crate::track`] found. `None` when it is gone or can't be read.
    pub(crate) fn again(&self, name: &str) -> Option<String> {
        let mut inputs = Inputs::new();
        if let Some(variable) = name.strip_prefix(VARIABLE) {
            add_variable(variable, &mut inputs);
        } else if let Some(file) = name.strip_prefix(FILE) {
            add_file(Path::new(file), &mut inputs).ok()?;
        } else if let Some(place) = name.strip_prefix(PLACE) {
            add_place(Path::new(place), &mut inputs).ok()?;
        } else if let Some(package) = name.strip_prefix(LEFT_OUT) {
            let package = Path::new(package);
            return Some(digest(&self.looked_at(package, self.left_out.get(package)?).ok()?));
        } else {
            return Some(digest(&watched([&PathBuf::from(name.strip_prefix(TREE)?)], &self.written).ok()?));
        }
        inputs.remove(name)
    }
}

/// The real path of what is at `path`, without links. `None` when nothing is there.
pub(crate) fn real(path: &Path) -> Result<Option<PathBuf>, String> {
    match fs::canonicalize(path) {
        Ok(path) => Ok(Some(path)),
        Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => Ok(None),
        Err(e) => Err(cannot(path, &e)),
    }
}

/// Each link that leads to what is at `path`: on the way there, at its end, and where another link led.
pub(crate) fn links_to(path: &Path) -> Result<Vec<PathBuf>, String> {
    let parts = |path: &Path| path.components().rev().map(|part| part.as_os_str().to_owned()).collect::<Vec<_>>();
    let (mut links, mut at, mut rest) = (Vec::new(), PathBuf::new(), parts(path));
    while let Some(part) = rest.pop() {
        if part == ".." {
            // No link is left in `at`, so this is the folder above.
            at.pop();
            continue;
        }
        at.push(part);
        if at.is_symlink() {
            // As many as Linux follows. More of them go round in a circle.
            if links.len() == 40 {
                return Err(format!("{} leads through too many links", path.display()));
            }
            rest.extend(parts(&fs::read_link(&at).map_err(|e| cannot(&at, &e))?));
            links.push(at.clone());
            at.pop();
        }
    }
    Ok(links)
}

/// The real path of `folder`, which may not be there yet; the folder it is in is.
fn place_of(folder: &Path) -> Result<PathBuf, String> {
    let above = folder.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let above = fs::canonicalize(above).map_err(|e| cannot(above, &e))?;
    Ok(above.join(folder.file_name().unwrap_or_default()))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use serde_json::json;

    use super::{Inputs, digest, reach};

    /// A small generator of numbers that look random and are the same in every run (xorshift).
    struct Numbers(u64);

    impl Numbers {
        fn below(&mut self, n: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            usize::try_from(self.0 % n as u64).expect("small")
        }

        /// Few letters and short, so that two lists are often the same letters cut in other places.
        fn word(&mut self) -> String {
            (0..self.below(4)).map(|_| ['a', 'b', ' '][self.below(3)]).collect()
        }
    }

    #[test]
    fn two_lists_of_inputs_have_one_digest_only_if_they_are_the_same() {
        let mut numbers = Numbers(0x9e37_79b9_7f4a_7c15);
        let (mut lists, mut digests) = (BTreeSet::new(), BTreeSet::new());
        for _ in 0..20_000 {
            let list: Inputs = (0..numbers.below(4)).map(|_| (numbers.word(), numbers.word())).collect();
            digests.insert(digest(&list));
            lists.insert(list);
        }
        assert!(lists.len() > 5_000, "{} lists are too few to tell", lists.len());
        assert_eq!(digests.len(), lists.len());
    }

    #[test]
    fn a_package_reaches_what_it_is_built_from_and_not_what_only_tests_need() {
        let dep = |id: &str, kinds: &[Option<&str>]| json!({ "pkg": id, "dep_kinds": kinds.iter().map(|k| json!({ "kind": k })).collect::<Vec<_>>() });
        let metadata = json!({ "resolve": { "nodes": [
            { "id": "app", "deps": [dep("lib", &[None]), dep("script", &[Some("build")]), dep("test", &[Some("dev")]), dep("both", &[Some("dev"), None])] },
            { "id": "lib", "deps": [dep("deep", &[None]), dep("app", &[None])] },
            { "id": "other", "deps": [dep("lib", &[None])] },
        ] } });
        assert_eq!(reach(&metadata, "app"), BTreeSet::from(["app", "both", "deep", "lib", "script"]));
    }
}
