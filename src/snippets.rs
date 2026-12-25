//! The JavaScript files crates bring along, which `wasm-bindgen` puts in `snippets/<crate>-<16 hex digits>/`. The
//! digits are of the crate, not of the files, so a changed file can keep its address. Rune's `web-build.sh` replaces
//! them with the start of a SHA-256 of the folder's files, also where the module imports from it; a split build does
//! the same, since the module's bytes are in the manifest's `build_id`.

use std::fs;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::failure::{Code, Failure};
use crate::split::{hex, sections};

const DIR: &str = "snippets";
const DIGITS: usize = 16;

fn io(what: &str, path: &Path, e: &std::io::Error) -> Failure {
    Failure::new(Code::Io, format!("{what} {}: {e}", path.display()))
}

/// Every file under `dir`, as its path from `root` with `/` between the parts, and its bytes. A link is an error:
/// it could lead out of the bundle.
fn files(root: &Path, dir: &Path, found: &mut Vec<(String, Vec<u8>)>) -> Result<(), Failure> {
    for entry in fs::read_dir(dir).map_err(|e| io("cannot read", dir, &e))? {
        let entry = entry.map_err(|e| io("cannot read", dir, &e))?;
        let path = entry.path();
        let kind = entry.file_type().map_err(|e| io("cannot read", &path, &e))?;
        if kind.is_dir() {
            files(root, &path, found)?;
        } else if let (true, Some(name)) = (kind.is_file(), path.strip_prefix(root).ok().and_then(Path::to_str)) {
            found.push((name.to_string(), fs::read(&path).map_err(|e| io("cannot read", &path, &e))?));
        } else {
            return Err(Failure::new(Code::BindgenFailed, format!("wasm-bindgen wrote {}, which is no plain file", path.display())));
        }
    }
    Ok(())
}

/// The digits for a folder with `files`, as Rune's script computes them.
fn digest(mut files: Vec<(String, Vec<u8>)>) -> String {
    files.sort();
    let mut hash = Sha256::new();
    for (name, bytes) in files {
        hash.update(format!("{}:{name}\0", name.chars().count()));
        hash.update((bytes.len() as u64).to_le_bytes());
        hash.update(bytes);
    }
    hex(&hash.finalize())[..DIGITS].to_string()
}

/// `folder` with other digits, or `None` if it doesn't end in a dash and 16 hex digits.
fn renamed(folder: &str, digits: &str) -> Option<String> {
    let (name, old) = folder.rsplit_once('-')?;
    let is_hash = old.len() == DIGITS && old.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    is_hash.then(|| format!("{name}-{digits}"))
}

/// Replaces `from` with `to`, of the same length, in the import section of `wasm`. `None` if it is no wasm module.
fn replace_in_imports(wasm: &mut [u8], from: &str, to: &str) -> Option<()> {
    let (from, to) = (from.as_bytes(), to.as_bytes());
    for (id, range) in sections(wasm)? {
        let section = wasm.get_mut(range)?;
        let mut at = 0;
        while id == 2 && at + from.len() <= section.len() {
            if section[at..].starts_with(from) {
                section[at..at + from.len()].copy_from_slice(to);
                at += from.len();
            } else {
                at += 1;
            }
        }
    }
    Some(())
}

/// Renames the snippet folders after their content, here and in `<name>.js`, `<name>.d.ts` and `<name>_bg.wasm`.
/// The bundle is the current folder; `check` is asked before each change.
pub(crate) fn name_by_content(name: &str, check: impl Fn() -> Result<(), Failure>) -> Result<(), Failure> {
    let dir = Path::new(DIR);
    if !fs::symlink_metadata(dir).is_ok_and(|m| m.is_dir()) {
        return Ok(());
    }
    let mut renames = Vec::new();
    for entry in fs::read_dir(dir).map_err(|e| io("cannot read", dir, &e))? {
        let entry = entry.map_err(|e| io("cannot read", dir, &e))?;
        let path = entry.path();
        let mut found = Vec::new();
        files(&path, &path, &mut found)?;
        let folder = entry.file_name().to_string_lossy().into_owned();
        // `wasm-bindgen` gives every folder digits. One without them keeps its name, so its address still works.
        if let Some(new) = renamed(&folder, &digest(found))
            && new != folder
        {
            renames.push((path, folder, new));
        }
    }
    for (path, _, new) in &renames {
        check()?;
        let to = dir.join(new);
        // Two versions of a crate can bring the same files.
        if to.exists() { fs::remove_dir_all(path) } else { fs::rename(path, &to) }.map_err(|e| io("cannot rename", path, &e))?;
    }
    let renames: Vec<(String, String)> = renames.iter().map(|(_, old, new)| (format!("{DIR}/{old}/"), format!("{DIR}/{new}/"))).collect();
    for path in [format!("{name}.js"), format!("{name}.d.ts")].map(PathBuf::from) {
        if path.is_file() {
            let mut text = fs::read_to_string(&path).map_err(|e| io("cannot read", &path, &e))?;
            for (old, new) in &renames {
                text = text.replace(old, new);
            }
            check()?;
            fs::write(&path, text).map_err(|e| io("cannot write", &path, &e))?;
        }
    }
    let path = PathBuf::from(format!("{name}_bg.wasm"));
    let mut wasm = fs::read(&path).map_err(|e| io("cannot read", &path, &e))?;
    for (old, new) in &renames {
        replace_in_imports(&mut wasm, old, new)
            .ok_or_else(|| Failure::new(Code::BindgenFailed, format!("wasm-bindgen wrote {}, which is no wasm module", path.display())))?;
    }
    check()?;
    fs::write(&path, wasm).map_err(|e| io("cannot write", &path, &e))
}

#[cfg(test)]
mod tests {
    use super::{digest, renamed, replace_in_imports};

    #[test]
    fn the_digits_are_those_of_runes_script() {
        // python3: sha256(b"3:a/b\0" + (2).to_bytes(8, "little") + b"hi" + b"1:c\0" + bytes(8)).hexdigest()[:16]
        let files = vec![("c".to_string(), Vec::new()), ("a/b".to_string(), b"hi".to_vec())];
        assert_eq!(digest(files), "2f5a68ae5e70fcf8");
    }

    #[test]
    fn only_digits_are_replaced() {
        assert_eq!(renamed("my-crate-0123456789abcdef", "ffffffffffffffff").as_deref(), Some("my-crate-ffffffffffffffff"));
        for other in ["crate", "crate-0123", "crate-0123456789ABCDEF", "crate-0123456789abcdefg"] {
            assert_eq!(renamed(other, "ffffffffffffffff"), None, "{other}");
        }
    }

    #[test]
    fn the_module_changes_only_where_it_imports() {
        let module = |import: &str| [b"\0asm\x01\0\0\0\x02\x05", import.as_bytes(), b"\x0b\x05x/a/y"].concat();
        let mut wasm = module("x/a/z");
        assert_eq!(replace_in_imports(&mut wasm, "x/a/", "x/b/"), Some(()));
        assert_eq!(wasm, module("x/b/z"));
        assert_eq!(replace_in_imports(&mut b"\0asm".to_vec(), "a", "b"), None);
    }
}
