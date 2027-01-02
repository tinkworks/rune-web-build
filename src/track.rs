//! What a build read that its key doesn't have yet: files outside the packages' folders (`include_str!("../../x")`),
//! what build scripts ask cargo to watch, and the variables of `env!` and `option_env!`. Rustc and cargo write these
//! down for each crate, so that cargo knows when to build it again; this reads the same notes.
//!
//! So it sees what cargo sees. A build script or a macro that reads something and doesn't tell cargo is not seen here
//! either, unless the file is in its package's folder. All of that is in the key: what [`walk`] leaves out there is
//! added here if a build script names nothing.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;

use serde_json::Value;

use crate::build::name_and_version;
use crate::key::{
    ENTRY, FILE, Inputs, Key, LEFT_OUT, LINK, LeftOut, PLACE, TREE, Written, add_file, add_place, add_variable, digest, links_to, real,
    text, watched,
};

/// A line of cargo's output that [`tracked`] needs.
pub(crate) fn message(line: &str) -> Option<Value> {
    let message: Value = serde_json::from_str(line).ok()?;
    matches!(message["reason"].as_str(), Some("compiler-artifact" | "build-script-executed")).then_some(message)
}

fn read(path: &Path) -> Result<String, String> {
    fs::read_to_string(path).map_err(|e| format!("cannot read cargo's note {}: {e}", path.display()))
}

/// The files in a dependency file as rustc and cargo write it for `make`: `output: file file`, a space in a name
/// written as `\ `.
fn files_in(notes: &str) -> Vec<PathBuf> {
    let lines = notes.lines().filter(|l| !l.starts_with('#')).filter_map(|l| l.split_once(": "));
    let mut files = Vec::new();
    for (_, list) in lines {
        let mut file = String::new();
        for part in list.split(' ') {
            if let Some(start) = part.strip_suffix('\\') {
                file.push_str(start);
                file.push(' ');
            } else {
                file.push_str(part);
                files.push(PathBuf::from(std::mem::take(&mut file)));
            }
        }
    }
    files.retain(|f| !f.as_os_str().is_empty());
    files
}

/// The variables in rustc's dependency file: `# env-dep:NAME=value`, or without a value when it is not set.
fn variables_in(notes: &str) -> impl Iterator<Item = String> {
    notes.lines().filter_map(|l| l.strip_prefix("# env-dep:")).map(|l| l.split('=').next().unwrap_or(l).to_string())
}

/// The values a build script printed for `key`. Cargo ignores spaces around a line.
fn said<'a>(output: &'a str, key: &str) -> impl Iterator<Item = &'a str> {
    output.lines().filter_map(move |l| l.trim().strip_prefix("cargo:")?.trim_start_matches(':').strip_prefix(key)?.strip_prefix('='))
}

/// `path` without `.` and `..`, by its text alone: it need not be there.
fn plain(path: &Path) -> PathBuf {
    path.components().fold(PathBuf::new(), |mut plain, part| {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                plain.pop();
            }
            part => plain.push(part),
        }
        plain
    })
}

fn notes_in(dir: &Path) -> Vec<PathBuf> {
    let entries = fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path());
    entries.filter(|p| p.extension().is_some_and(|e| e == "d")).collect()
}

/// Whether rustc wrote these notes: it gives each file it read a line of its own too, `file:`. Cargo doesn't.
fn is_of_rustc(notes: &str) -> bool {
    notes.lines().any(|l| l.strip_suffix(':').is_some_and(|file| !file.contains(": ")))
}

/// The dependency files of the crate in `artifact`, and, for a crate whose output cargo copied out of the folder it
/// was built in, those that have its variables: cargo's own note beside the copy has only files.
fn notes_of(artifact: &Value, written: &Written) -> Result<(Vec<PathBuf>, Vec<PathBuf>), String> {
    let id = artifact["package_id"].as_str().unwrap_or_default();
    let missing = || format!("cargo left no note of what {id} read");
    let output = artifact["filenames"].as_array().into_iter().flatten().find_map(Value::as_str).map(Path::new);
    let (output, dir) = output.and_then(|o| Some((o, o.parent()?))).ok_or_else(missing)?;
    let kinds = artifact["target"]["kind"].as_array().into_iter().flatten();
    if kinds.clone().any(|k| k == "custom-build") {
        let notes = notes_in(dir);
        return if notes.is_empty() { Err(missing()) } else { Ok((notes, Vec::new())) };
    }
    let stem = output.file_stem().unwrap_or_default().to_string_lossy();
    // Only libraries have `lib` before the name, and wasm ones don't.
    let names = [dir.join(format!("{stem}.d")), dir.join(format!("{}.d", stem.strip_prefix("lib").unwrap_or(&stem)))];
    let note = names.into_iter().find(|p| p.is_file()).ok_or_else(missing)?;
    // The folder's name doesn't tell: a profile can have that of any folder of cargo's.
    if is_of_rustc(&read(&note)?) {
        return Ok((vec![note], Vec::new()));
    }
    // Where cargo built it. Beside the copy there can be notes of a time when that was the same folder.
    let [target, build, ..] = written.cargo.as_slice() else { return Err(missing()) };
    let dir = build.join(dir.strip_prefix(target).map_err(|_| missing())?);
    // Newer cargos build in `build/<package>/<hash>/out`, older ones in `deps`. Notes of earlier builds may be there
    // too: a variable too many does no harm.
    let mut copied = Vec::new();
    for unit in fs::read_dir(dir.join("build").join(name_and_version(id).0)).into_iter().flatten().flatten() {
        copied.extend(notes_in(&unit.path().join("out")));
    }
    let stem = stem.replace('-', "_");
    copied
        .extend(notes_in(&dir.join("deps")).into_iter().filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with(&stem))));
    if copied.is_empty() { Err(missing()) } else { Ok((vec![note], copied)) }
}

/// Whether a file last written at `written` is as it was at `start`. In the same tick of the clock nobody can say. A
/// file system that keeps whole seconds has a tick of one.
fn is_before(written: SystemTime, start: SystemTime) -> bool {
    let since = |time: SystemTime| time.duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default();
    let (written, start) = (since(written), since(start));
    if written.subsec_nanos() == 0 { written.as_secs() < start.as_secs() } else { written < start }
}

/// An error if the file at `path` was written after `start`: then the build may have read what was there before, also if
/// it is the same again now.
fn file_unchanged_since(start: SystemTime, path: &Path) -> Result<(), String> {
    if fs::metadata(path).and_then(|m| m.modified()).is_ok_and(|written| is_before(written, start)) {
        return Ok(());
    }
    Err(format!("{} was written during the build", path.display()))
}

/// The same for the links that lead to `path`: one may have led elsewhere. Those in one of `written` are the build's own.
fn links_unchanged_since(start: SystemTime, path: &Path, written: &[PathBuf]) -> Result<(), String> {
    for link in links_to(path)?.iter().filter(|link| !written.iter().any(|w| link.starts_with(w))) {
        if !fs::symlink_metadata(link).and_then(|m| m.modified()).is_ok_and(|made| is_before(made, start)) {
            return Err(format!("the link {} was made during the build", link.display()));
        }
    }
    Ok(())
}

/// An error if a file or a link in `inputs`, or a link on the way to one, was written after `start`.
fn unchanged_since(start: SystemTime, inputs: &Inputs, written: &[PathBuf]) -> Result<(), String> {
    let mut folders = BTreeSet::new();
    for name in inputs.keys() {
        if let Some(file) = name.strip_prefix(FILE).map(Path::new) {
            file_unchanged_since(start, file)?;
            if folders.insert(file.parent()) || file.is_symlink() {
                links_unchanged_since(start, file, written)?;
            }
        } else if let Some(path) = name.strip_prefix(LINK).or_else(|| name.strip_prefix(PLACE)) {
            links_unchanged_since(start, Path::new(path), written)?;
        }
    }
    Ok(())
}

/// The same for the folders in `inputs` too: something came, went or got another name. A folder that holds one of
/// `own` can't tell, since the build itself makes and removes those.
fn all_unchanged_since(start: SystemTime, inputs: &Inputs, own: &[PathBuf]) -> Result<(), String> {
    unchanged_since(start, inputs, own)?;
    let folders = inputs.keys().filter_map(|name| name.strip_prefix(ENTRY)).map(Path::new);
    for folder in folders.filter(|folder| !own.iter().any(|w| w.parent() == Some(folder))) {
        if !fs::metadata(folder).and_then(|m| m.modified()).is_ok_and(|changed| is_before(changed, start)) {
            return Err(format!("{} was changed during the build", folder.display()));
        }
    }
    Ok(())
}

/// What the build that said `messages`, begun at `start`, read beside the inputs in `key`. `left_out` is
/// [`Key::left_out`] as it is after the build.
pub(crate) fn tracked(messages: &[Value], key: &Key, left_out: &BTreeMap<PathBuf, LeftOut>, start: SystemTime) -> Result<Inputs, String> {
    let mut found = Inputs::new();
    let (mut files, mut variables, mut generated) = (BTreeSet::new(), BTreeSet::new(), Vec::new());
    for message in messages {
        if message["reason"] == "compiler-artifact" {
            let (notes, copied) = notes_of(message, &key.written)?;
            for note in &notes {
                let note = read(note)?;
                files.extend(files_in(&note).into_iter().map(|f| key.workspace.join(f)));
                variables.extend(variables_in(&note));
            }
            for note in &copied {
                variables.extend(variables_in(&read(note)?));
            }
            continue;
        }
        let id = message["package_id"].as_str().unwrap_or_default();
        let (Some(package), Some(out)) = (key.packages.get(id), message["out_dir"].as_str().map(Path::new)) else {
            return Err(format!("cargo ran a build script of {id}, which cargo metadata doesn't have"));
        };
        let unit = out.parent().unwrap_or(out);
        let output = read(&Some(unit.join("run/stdout")).filter(|p| p.is_file()).unwrap_or_else(|| unit.join("output")))?;
        let mut names_nothing = true;
        files.extend(said(&output, "rerun-if-changed").inspect(|_| names_nothing = false).map(|f| package.join(f)));
        variables.extend(said(&output, "rerun-if-env-changed").inspect(|_| names_nothing = false).map(str::to_string));
        // Only a package at a path has an entry: for the others cargo doesn't look at the folder.
        if let Some(folders) = left_out.get(package).filter(|_| names_nothing) {
            if key.left_out.get(package) != Some(folders) {
                return Err(format!("a folder that is not read as part of {} came or went during the build", package.display()));
            }
            let now = key.looked_at(package, folders)?;
            all_unchanged_since(start, &now, &key.written.own)?;
            found.insert(format!("{LEFT_OUT}{}", text(package)?), digest(&now));
        }
        generated.push(plain(out));
    }

    for variable in variables {
        add_variable(&variable, &mut found);
    }
    // Pinned by Cargo.lock, or made in this build out of the other inputs.
    let known = [key.cargo_home.join("registry"), key.cargo_home.join("git")];
    for file in files {
        let plain = plain(&file);
        let there = real(&file)?;
        // A link in one of these folders can lead out of it, to a file that nothing pins and no build makes.
        let mut is_in = false;
        for dir in known.iter().chain(&generated).filter(|dir| plain.starts_with(dir)) {
            is_in |= match (&there, real(dir)?) {
                (Some(there), Some(dir)) => there.starts_with(dir),
                _ => true,
            };
        }
        if is_in {
            continue;
        }
        let Some(real) = there else {
            return Err(format!("cargo watches {}, which is not there: it runs that build script every time", plain.display()));
        };
        add_place(&file, &mut found)?;
        if real.is_dir() {
            let now = watched([&real], &key.written)?;
            all_unchanged_since(start, &now, &key.written.own)?;
            found.insert(format!("{TREE}{}", text(&real)?), digest(&now));
        } else if !key.inputs.contains_key(&format!("{FILE}{}", text(&real)?)) {
            // Only the real path tells: behind a linked folder, `..` in the text can name another file.
            add_file(&real, &mut found)?;
        }
    }
    found.retain(|name, _| !key.inputs.contains_key(name));

    // That the hashes are the same before and after doesn't tell: something can change and be changed back.
    // A build script can make links in its own folder, and anybody in the rest of cargo's.
    let mut written = key.written.own.clone();
    for folder in generated {
        written.extend(real(&folder)?);
        written.push(folder);
    }
    for inputs in [&key.inputs, &found] {
        unchanged_since(start, inputs, &written)?;
    }
    for program in &key.programs {
        file_unchanged_since(start, program)?;
        links_unchanged_since(start, program, &written)?;
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use std::time::{Duration, SystemTime};

    use super::{files_in, is_before, is_of_rustc, plain, said, variables_in};

    const NOTES: &str = "/t/app.d: app/src/lib.rs app/src/../../a\\ b.txt\n\n/t/app.wasm: app/src/lib.rs\n\napp/src/lib.rs:\napp/src/../../a\\ b.txt:\n\n# env-dep:SET=a=b\n# env-dep:NOT_SET\n";

    #[test]
    fn reads_the_files_and_variables_of_a_dependency_file() {
        assert_eq!(files_in(NOTES), ["app/src/lib.rs", "app/src/../../a b.txt", "app/src/lib.rs"].map(PathBuf::from));
        assert_eq!(variables_in(NOTES).collect::<Vec<_>>(), ["SET", "NOT_SET"]);
    }

    #[test]
    fn tells_notes_of_rustc_from_those_of_cargo() {
        assert!(is_of_rustc(NOTES));
        assert!(!is_of_rustc("/t/out/app.wasm: /w/app/src/lib.rs /w/a\\ b.txt\n"));
        assert!(!is_of_rustc("/t/out/app.wasm: /w/app/src/lib.rs /w/ends-so:\n"));
    }

    #[test]
    fn reads_both_ways_a_build_script_speaks_to_cargo() {
        let output = "cargo::rerun-if-changed=a\ncargo:rerun-if-changed=b=c\nrerun-if-changed=d\ncargo::rerun-if-env-changed=E\n";
        assert_eq!(said(output, "rerun-if-changed").collect::<Vec<_>>(), ["a", "b=c"]);
        assert_eq!(said(output, "rerun-if-env-changed").collect::<Vec<_>>(), ["E"]);

        let spaced = "  cargo::rerun-if-changed=a b\n\tcargo:rerun-if-env-changed=E\ncargo::rerun-if-env-changed=F \r\n";
        assert_eq!(said(spaced, "rerun-if-changed").collect::<Vec<_>>(), ["a b"]);
        assert_eq!(said(spaced, "rerun-if-env-changed").collect::<Vec<_>>(), ["E", "F"]);
    }

    #[test]
    fn a_plain_path_has_no_steps_back() {
        assert_eq!(plain(Path::new("/w/app/./src/../../shared/a")), Path::new("/w/shared/a"));
    }

    #[test]
    fn a_file_written_in_the_tick_the_build_began_in_is_not_known_to_be_older() {
        let at = |millis| SystemTime::UNIX_EPOCH + Duration::from_millis(millis);
        assert!(is_before(at(9_996), at(10_004)));
        assert!(!is_before(at(10_004), at(10_004)));
        assert!(!is_before(at(10_000), at(10_004)), "a whole second can be any time in it");
        assert!(is_before(at(9_000), at(10_004)));
    }
}
