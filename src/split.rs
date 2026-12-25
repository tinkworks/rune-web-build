//! `--split`: Rune's `rune split` cuts the module cargo built into `main`, a `shared` chunk and one chunk per split
//! point, with a manifest that the page's chunk loader reads. The order is that of Rune's `scripts/web-build.sh
//! --split`, so the chunks are the same bytes: cargo with [`FLAGS`], `rune split`, `wasm-bindgen` on `main` alone, the
//! snippet folders named by content ([`crate::snippets`]), the function names removed, `wasm-opt` if asked for, `rune split --finalize-manifest`.
//!
//! What differs is Brotli. The manifest has each file's Brotli size, and Rune's script measures it by compressing the
//! file and throwing the result away. Here it is the size of the copy that is written anyway, so the manifest is
//! written after the copies ([`Split::manifest`]).

use std::ffi::OsString;
use std::fmt::Write as _;
use std::fs;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::bundle::Staging;
use crate::compress::Sized;
use crate::failure::{Code, Failure};
use crate::snippets;

/// What rustc needs for a module that `rune split` can cut: Rune's own switch for its split points, and the
/// relocations and separate data segments that say what belongs to which function. Word for word as in Rune's
/// script: cargo puts the flags in the symbol names, and so in the chunks' order and bytes.
const FLAGS: [&str; 6] = ["--cfg", "rune_wasm_split", "-C", "link-arg=--emit-relocs", "-C", "link-arg=--no-merge-data-segments"];

/// Where `rune split` works, inside the build's own folder. Gone before anything is compressed.
const DIR: &str = ".split";
/// What `rune split` calls its manifest, in [`DIR`].
const MANIFEST: &str = "split-manifest.json";

/// The variable to set for cargo, and its value: the caller's own flags, then [`FLAGS`]. Cargo reads
/// `CARGO_ENCODED_RUSTFLAGS` and, only if that is not set, `RUSTFLAGS`, so the flags go into the one it will read.
pub(crate) fn rustflags(encoded: Option<OsString>, plain: Option<OsString>) -> (&'static str, OsString) {
    let (variable, mut value, between) = match encoded {
        Some(encoded) => ("CARGO_ENCODED_RUSTFLAGS", encoded, "\u{1f}"),
        None => ("RUSTFLAGS", plain.unwrap_or_default(), " "),
    };
    for flag in FLAGS {
        if !value.is_empty() {
            value.push(between);
        }
        value.push(flag);
    }
    (variable, value)
}

/// Rune takes only such a tag; it becomes part of file names.
pub(crate) fn chunk_tag(tag: &str) -> Result<String, String> {
    let plain = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit();
    if !tag.starts_with(plain) || !tag.chars().all(|c| plain(c) || c == '_' || c == '-') {
        return Err("a tag is lower-case letters, digits, _ and -, and starts with a letter or digit".to_string());
    }
    Ok(tag.to_string())
}

fn failed(message: impl Into<String>) -> Failure {
    Failure::new(Code::SplitFailed, message)
}

fn io(what: &str, path: &Path, e: &std::io::Error) -> Failure {
    Failure::new(Code::Io, format!("{what} {}: {e}", path.display()))
}

/// A module that has been cut, and what is needed to finish it.
pub(crate) struct Split<'a> {
    /// The `rune` to run, with its folder: it is run with another `PATH`.
    rune: &'a Path,
    staging: &'a Staging,
    tag: Option<&'a str>,
    /// `main`, relative to [`DIR`].
    main: String,
    /// `shared` and the split points' chunks, relative to [`DIR`].
    chunks: Vec<String>,
}

/// The entries of `manifest` that name a file, `main` first.
fn entries(manifest: &mut Value) -> Vec<&mut Value> {
    let Some(all) = manifest.as_object_mut() else { return Vec::new() };
    let (mut main, mut rest) = (None, Vec::new());
    for (key, value) in all.iter_mut() {
        match key.as_str() {
            "main" => main = Some(value),
            "shared" if !value.is_null() => rest.insert(0, value),
            "chunks" => rest.extend(value.as_array_mut().into_iter().flatten()),
            _ => {}
        }
    }
    main.into_iter().chain(rest).collect()
}

/// The files a manifest names: `main`, and the others. Each is one plain name, since they are moved and written.
fn files_of(manifest: &mut Value) -> Result<(String, Vec<String>), Failure> {
    if !manifest["main"].is_object() || !manifest["chunks"].is_array() {
        return Err(failed(format!("rune split's {MANIFEST} has no `main` or no `chunks`")));
    }
    let mut files = Vec::new();
    for entry in entries(manifest) {
        match entry["file"].as_str() {
            Some(file) if !file.is_empty() && !file.starts_with('.') && !file.contains(['/', '\\']) => files.push(file.to_string()),
            _ => return Err(failed(format!("rune split's {MANIFEST} names a file {}, which is no plain file name", entry["file"]))),
        }
    }
    let main = files.remove(0);
    Ok((main, files))
}

/// Reads the manifest in [`DIR`]. The working folder is the current one.
fn read_manifest() -> Result<Value, Failure> {
    let path = Path::new(DIR).join(MANIFEST);
    let text = fs::read_to_string(&path).map_err(|e| failed(format!("rune split succeeded and {} can't be read: {e}", path.display())))?;
    serde_json::from_str(&text).map_err(|e| failed(format!("rune split's {} is not JSON: {e}", path.display())))
}

/// The manifest in [`DIR`] and the files it names, each of which has to be there.
fn read_files() -> Result<(Value, String, Vec<String>), Failure> {
    let mut manifest = read_manifest()?;
    let (main, chunks) = files_of(&mut manifest)?;
    for file in std::iter::once(&main).chain(&chunks) {
        if !fs::symlink_metadata(Path::new(DIR).join(file)).is_ok_and(|m| m.is_file()) {
            return Err(failed(format!("rune split's {MANIFEST} names {file}, which it didn't write as a file")));
        }
    }
    Ok((manifest, main, chunks))
}

impl<'a> Split<'a> {
    /// Cuts `wasm`, the module cargo built.
    pub(crate) fn cut(rune: &'a Path, staging: &'a Staging, wasm: &Path, tag: Option<&'a str>) -> Result<Self, Failure> {
        let mut split = Self { rune, staging, tag, main: String::new(), chunks: Vec::new() };
        // `--pre-opt`: the files are not final yet, so Rune leaves their sizes for later.
        let dir = split.dir();
        split.run(|cmd| cmd.arg(wasm).arg("--out-dir").arg(dir).arg("--pre-opt"))?;
        (_, split.main, split.chunks) = staging.inside(read_files)?;
        Ok(split)
    }

    fn dir(&self) -> PathBuf {
        self.staging.dir().join(DIR)
    }

    /// Runs `rune split`. Without a `PATH`: Rune compresses every file once more, only for its size, when it finds a
    /// `brotli` program there, and it starts nothing else.
    fn run(&self, args: impl FnOnce(&mut Command) -> &mut Command) -> Result<(), Failure> {
        let mut cmd = Command::new(self.rune);
        args(cmd.arg("split"));
        if let Some(tag) = self.tag {
            cmd.args(["--chunk-tag", tag]);
        }
        let status = cmd
            .env("PATH", "")
            .stdin(self.staging.lock_for_child()?)
            .stdout(Stdio::from(std::io::stderr()))
            .status()
            .map_err(|e| failed(format!("cannot run rune: {e}")))?;
        self.staging.check()?;
        if !status.success() {
            return Err(failed(format!("rune split failed ({status})")));
        }
        Ok(())
    }

    /// `main` as `rune split` wrote it, for `wasm-bindgen`.
    pub(crate) fn main(&self) -> PathBuf {
        self.dir().join(&self.main)
    }

    /// The chunks, for `wasm-opt`.
    pub(crate) fn chunks(&self) -> impl Iterator<Item = PathBuf> {
        self.chunks.iter().map(|chunk| self.dir().join(chunk))
    }

    /// After `wasm-bindgen --out-name <name>`: names its snippet folders by content, and takes the function names out of
    /// the chunks unless they are to be kept. `wasm-bindgen` does the latter for `main`.
    pub(crate) fn tidy(&self, name: &str, keep_names: bool) -> Result<(), Failure> {
        self.staging.inside(|| {
            snippets::name_by_content(name, || self.staging.check())?;
            if keep_names {
                return Ok(());
            }
            for chunk in &self.chunks {
                let path = Path::new(DIR).join(chunk);
                let wasm = fs::read(&path).map_err(|e| io("cannot read", &path, &e))?;
                let without = without_names(&wasm).ok_or_else(|| failed(format!("rune split wrote {chunk}, which is no wasm module")))?;
                self.staging.check()?;
                fs::write(&path, without).map_err(|e| io("cannot write", &path, &e))?;
            }
            Ok(())
        })
    }

    /// Lets Rune name the chunks after their final bytes and put the build's id in `module`, the finished `main`.
    /// Then moves them all into the bundle. Returns the manifest, which is not in the bundle yet.
    pub(crate) fn finalize(&self, module: &str) -> Result<Value, Failure> {
        let dir = Path::new(DIR);
        let rename = |from: &Path, to: &Path| {
            self.staging.check()?;
            fs::rename(from, to).map_err(|e| io("cannot move to", to, &e))
        };
        self.staging.inside(|| rename(Path::new(module), &dir.join(&self.main)))?;
        let folder = self.dir();
        self.run(|cmd| cmd.arg("--finalize-manifest").arg(folder))?;
        self.staging.inside(|| {
            let (mut manifest, main, chunks) = read_files()?;
            rename(&dir.join(main), Path::new(module))?;
            for chunk in &chunks {
                if fs::symlink_metadata(chunk).is_ok() {
                    return Err(failed(format!("rune split's chunk {chunk} has the name of another file of the bundle")));
                }
                rename(&dir.join(chunk), Path::new(chunk))?;
            }
            self.staging.check()?;
            fs::remove_dir_all(dir).map_err(|e| io("cannot remove", dir, &e))?;
            manifest["main"]["file"] = module.into();
            Ok(manifest)
        })
    }

    /// Writes the manifest into the bundle, with the sizes in `files` and each file's SHA-256, which the page's loader
    /// checks. Returns its name.
    pub(crate) fn manifest(&self, mut manifest: Value, files: &[Sized]) -> Result<PathBuf, Failure> {
        let path = PathBuf::from(self.tag.map_or_else(|| MANIFEST.to_string(), |tag| format!("split-manifest-{tag}.json")));
        self.staging.inside(|| {
            for entry in entries(&mut manifest) {
                let file = PathBuf::from(entry["file"].as_str().unwrap_or_default());
                let sized = files
                    .iter()
                    .find(|f| f.path == file)
                    .ok_or_else(|| failed(format!("{} is in the manifest and not among the compressed files", file.display())))?;
                let bytes = fs::read(&file).map_err(|e| io("cannot read", &file, &e))?;
                entry["raw_bytes"] = sized.raw.into();
                entry["brotli_bytes"] = sized.brotli.into();
                entry["sha256"] = hex(&Sha256::digest(&bytes)).into();
            }
            let text = serde_json::to_string_pretty(&manifest).map_err(|e| failed(format!("cannot write the manifest: {e}")))?;
            self.staging.check()?;
            fs::write(&path, text + "\n").map_err(|e| io("cannot write", &path, &e))
        })?;
        Ok(path)
    }
}

/// `bytes` as lower-case hex digits.
pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::new(), |mut hex, byte| {
        let _ = write!(hex, "{byte:02x}");
        hex
    })
}

/// A `u32` in LEB128 at the start of `bytes`, and what follows it.
fn leb128(bytes: &[u8]) -> Option<(usize, &[u8])> {
    let mut value = 0_u64;
    for (i, byte) in bytes.iter().enumerate().take(5) {
        value |= u64::from(byte & 0x7f) << (7 * i);
        if byte & 0x80 == 0 {
            return Some((usize::try_from(u32::try_from(value).ok()?).ok()?, bytes.get(i + 1..)?));
        }
    }
    None
}

/// Each section of `wasm`: its id, and where its content is. `None` if it is no wasm module.
pub(crate) fn sections(wasm: &[u8]) -> Option<Vec<(u8, Range<usize>)>> {
    let mut rest = wasm.strip_prefix(b"\0asm\x01\0\0\0")?;
    let mut found = Vec::new();
    while let Some((id, after)) = rest.split_first() {
        let (len, body) = leb128(after)?;
        rest = body.split_at_checked(len)?.1;
        let end = wasm.len() - rest.len();
        found.push((*id, end - len..end));
    }
    Some(found)
}

/// `wasm` less its custom sections called `name`; every other byte is kept. `None` if it is no wasm module.
fn without_names(wasm: &[u8]) -> Option<Vec<u8>> {
    let sections = sections(wasm)?;
    let mut out = wasm[..8].to_vec();
    let mut start = 8;
    for (id, content) in sections {
        let whole = start..content.end;
        start = content.end;
        let is_names = id == 0 && {
            let (len, name) = leb128(&wasm[content])?;
            name.get(..len)? == b"name"
        };
        if !is_names {
            out.extend_from_slice(&wasm[whole]);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{chunk_tag, entries, files_of, rustflags, without_names};

    const ADDED: &str = "--cfg rune_wasm_split -C link-arg=--emit-relocs -C link-arg=--no-merge-data-segments";

    #[test]
    fn the_flags_go_after_the_callers_in_the_variable_cargo_reads() {
        assert_eq!(rustflags(None, None), ("RUSTFLAGS", ADDED.into()));
        assert_eq!(rustflags(None, Some("-C a=b".into())), ("RUSTFLAGS", format!("-C a=b {ADDED}").into()));
        let encoded = ADDED.replace(' ', "\u{1f}");
        assert_eq!(
            rustflags(Some("-Ca=b c".into()), Some("ignored".into())),
            ("CARGO_ENCODED_RUSTFLAGS", format!("-Ca=b c\u{1f}{encoded}").into())
        );
        assert_eq!(rustflags(Some("".into()), None), ("CARGO_ENCODED_RUSTFLAGS", encoded.into()));
    }

    #[test]
    fn a_tag_is_what_rune_takes() {
        for good in ["webgl", "0a", "a_b-c"] {
            assert_eq!(chunk_tag(good).as_deref(), Ok(good));
        }
        for bad in ["", "-a", "_a", "A", "a.b", "a/b", "é"] {
            assert!(chunk_tag(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_manifest_names_main_then_shared_then_the_chunks() {
        let mut manifest = json!({ "chunks": [{ "file": "b.wasm" }, { "file": "a.wasm" }], "main": { "file": "main.wasm" }, "shared": { "file": "s.wasm" } });
        let files = files_of(&mut manifest).expect("files");
        assert_eq!(files, ("main.wasm".to_string(), ["s.wasm", "b.wasm", "a.wasm"].map(String::from).to_vec()));
        manifest["shared"] = json!(null);
        assert_eq!(entries(&mut manifest).len(), 3);
    }

    #[test]
    fn a_manifest_that_leads_out_of_the_folder_is_an_error() {
        for file in [json!("../a.wasm"), json!("/a.wasm"), json!("a\\b"), json!(".."), json!(""), json!(null), json!(1)] {
            let mut manifest = json!({ "main": { "file": "main.wasm" }, "chunks": [{ "file": file }] });
            assert!(files_of(&mut manifest).is_err(), "{file}");
        }
        for mut manifest in [json!({}), json!([]), json!({ "main": {} }), json!({ "chunks": [] })] {
            assert!(files_of(&mut manifest).is_err(), "{manifest}");
        }
    }

    const HEAD: &[u8] = b"\0asm\x01\0\0\0";

    #[test]
    fn only_the_name_section_goes() {
        let type_section = b"\x01\x04\x01\x60\0\0";
        // "names" and a section that is not custom are no name section. The length is written in two bytes.
        let other = b"\0\x07\x05names\x09";
        let long_name = b"\0\x87\0\x04name\x01\x02";
        let wasm = [HEAD, type_section, long_name, other, b"\0\x05\x04name"].concat();
        assert_eq!(without_names(&wasm), Some([HEAD, type_section, other].concat()));
        assert_eq!(without_names(HEAD), Some(HEAD.to_vec()));
    }

    #[test]
    fn what_is_cut_short_is_no_module() {
        for bad in [&b""[..], b"\0asm", b"\0asm\x02\0\0\0"] {
            assert_eq!(without_names(bad), None);
        }
        for section in
            [&b"\0"[..], b"\0\x09\x04name", b"\0\x02\x04n", b"\x01\x80", b"\x01\xff\xff\xff\xff\xff\x01", b"\x01\xff\xff\xff\xff\x7f"]
        {
            assert_eq!(without_names(&[HEAD, section].concat()), None, "{section:?}");
        }
    }
}
