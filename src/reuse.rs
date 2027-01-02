//! The record of a build, a file in its bundle: the key ([`crate::key`]), what else the build read ([`crate::track`]),
//! the SHA-256 of each file of the bundle, and what the report says of them. The next build to the same folder answers from
//! the bundle if all of it is still so. If one thing differs, or can't be read, it builds.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Value, json};

use crate::bundle::{MARKER, SIGN, Staging};
use crate::compress::Sized;
use crate::failure::{Code, Failure};
use crate::key::{As, FILE, Inputs, Key, Written, digest, text, walk};

/// In a bundle that can be reused.
pub(crate) const RECORD: &str = ".rune-web-build.key";

/// What the report says of the files.
#[derive(Debug)]
pub(crate) struct Made {
    pub(crate) bindgen_version: String,
    pub(crate) module_before_opt: u64,
    pub(crate) module_after_opt: u64,
    pub(crate) files: Vec<Sized>,
}

/// The files of the bundle in `dir`, but for this tool's own, by their path in it.
fn contents(dir: &Path) -> Result<Inputs, String> {
    let mut all = Inputs::new();
    walk(dir, As::Bundle, &Written::default(), &mut all)?;
    let mut contents = Inputs::new();
    for (name, hash) in all {
        // A bundle has no links; one in it is a change, and keeps its name.
        let name = name.strip_prefix(FILE).and_then(|f| Path::new(f).strip_prefix(dir).ok()).and_then(Path::to_str).unwrap_or(&name);
        if ![MARKER, SIGN, RECORD].contains(&name) {
            contents.insert(name.to_string(), hash);
        }
    }
    Ok(contents)
}

fn map(value: &Value) -> Option<Inputs> {
    value.as_object()?.iter().map(|(name, hash)| Some((name.clone(), hash.as_str()?.to_string()))).collect()
}

fn made(record: &Value) -> Option<Made> {
    let file = |f: &Value| {
        Some(Sized {
            path: PathBuf::from(f["path"].as_str()?),
            raw: f["raw"].as_u64()?,
            gzip: f["gzip"].as_u64()?,
            brotli: f["brotli"].as_u64()?,
            gzip_time: Duration::ZERO,
            brotli_time: Duration::ZERO,
        })
    };
    Some(Made {
        bindgen_version: record["wasm_bindgen"].as_str()?.to_string(),
        module_before_opt: record["module_before_opt"].as_u64()?,
        module_after_opt: record["module_after_opt"].as_u64()?,
        files: record["files"].as_array()?.iter().map(file).collect::<Option<_>>()?,
    })
}

/// The names whose hashes differ between `was` and `is`, as one line; `None` if there are none.
fn differs(was: &Inputs, is: &Inputs) -> Option<String> {
    let gone = was.iter().filter(|(name, hash)| is.get(*name) != Some(*hash)).map(|(name, _)| name);
    let new = is.keys().filter(|name| !was.contains_key(*name));
    let names: Vec<&str> = gone.chain(new).map(String::as_str).collect();
    let (first, rest) = names.split_at(names.len().min(3));
    match (first, rest) {
        ([], _) => None,
        (first, []) => Some(first.join(", ")),
        (first, rest) => Some(format!("{} and {} more", first.join(", "), rest.len())),
    }
}

/// The bundle in `out`, and its digest, if it is what a build with `key` would make. Else why not.
pub(crate) fn earlier(out: &Path, key: &Key) -> Result<(Made, String), String> {
    let path = out.join(RECORD);
    if !path.is_file() {
        return Err("there is no earlier bundle with a key".to_string());
    }
    let record = fs::read(&path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let record: Value = serde_json::from_slice(&record).unwrap_or_default();
    let parts = (map(&record["inputs"]), map(&record["tracked"]), map(&record["bundle"]), made(&record));
    let (Some(inputs), Some(tracked), Some(bundle), Some(made)) = parts else {
        return Err(format!("{} is not a record this version can read", path.display()));
    };
    if let Some(names) = differs(&inputs, &key.inputs) {
        return Err(format!("changed since the earlier bundle: {names}"));
    }
    let now = tracked.keys().filter_map(|name| Some((name.clone(), key.again(name)?))).collect();
    if let Some(names) = differs(&tracked, &now) {
        return Err(format!("changed since the earlier bundle: {names}"));
    }
    if let Some(names) = differs(&bundle, &contents(out)?) {
        return Err(format!("the earlier bundle is not as it was built: {names}"));
    }
    Ok((made, digest(inputs.iter().chain(&tracked))))
}

/// Writes the record of a finished build into its folder and returns the digest.
pub(crate) fn record(staging: &Staging, inputs: &Inputs, tracked: &Inputs, made: &Made) -> Result<String, Failure> {
    let failed = |e: String| Failure::new(Code::Io, e);
    let mut files = Vec::new();
    for f in &made.files {
        files.push(json!({ "path": text(&f.path).map_err(failed)?, "raw": f.raw, "gzip": f.gzip, "brotli": f.brotli }));
    }
    staging.inside(|| {
        let record = json!({
            "inputs": inputs,
            "tracked": tracked,
            "bundle": contents(Path::new(".")).map_err(failed)?,
            "wasm_bindgen": made.bindgen_version,
            "module_before_opt": made.module_before_opt,
            "module_after_opt": made.module_after_opt,
            "files": files,
        });
        staging.check()?;
        fs::write(RECORD, format!("{record:#}\n")).map_err(|e| Failure::new(Code::Io, format!("cannot write {RECORD}: {e}")))
    })?;
    Ok(digest(inputs.iter().chain(tracked)))
}

/// The key as it is after the build. An error if something in it changed since `before`: then nobody can say which of the
/// two the build read.
pub(crate) fn still(before: Key, after: &Key) -> Result<Key, String> {
    match differs(&before.inputs, &after.inputs) {
        Some(names) => Err(format!("changed during the build: {names}")),
        None => Ok(before),
    }
}

#[cfg(test)]
mod tests {
    use super::{Inputs, differs};
    use crate::key::sha256;

    fn inputs(all: &[(&str, &str)]) -> Inputs {
        all.iter().map(|(name, value)| ((*name).to_string(), sha256(value))).collect()
    }

    #[test]
    fn says_what_changed_came_and_went() {
        let was = inputs(&[("a", "1"), ("b", "1"), ("c", "1")]);
        assert_eq!(differs(&was, &was), None);
        assert_eq!(differs(&was, &inputs(&[("a", "2"), ("b", "1"), ("d", "1")])).as_deref(), Some("a, c, d"));
        assert_eq!(differs(&was, &inputs(&[("d", "1")])).as_deref(), Some("a, b, c and 1 more"));
    }
}
