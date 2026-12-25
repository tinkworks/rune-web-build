//! The size budget: a checked-in JSON file with the most raw, gzip and Brotli bytes each file of the bundle may
//! have. Its entries have the names of the report's `files`, so a report's can be copied into it.
//!
//! Whatever would leave a limit unchecked is an error, not a pass: a key it doesn't know, a missing limit, a file
//! named twice, no files at all, and a file that the bundle doesn't have.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use crate::compress::Sized;
use crate::failure::{Code, Failure};
use crate::report::grouped;

const LIMITS: [&str; 3] = ["raw_bytes", "gzip_bytes", "brotli_bytes"];

#[derive(Debug)]
pub(crate) struct Budget {
    /// Where it was read from.
    file: PathBuf,
    limits: Vec<Limit>,
}

#[derive(Debug)]
struct Limit {
    /// Relative to the bundle.
    path: PathBuf,
    raw: u64,
    gzip: u64,
    brotli: u64,
}

/// A bundle that is within its budget.
#[derive(Debug)]
pub(crate) struct Within {
    pub(crate) file: PathBuf,
    pub(crate) checked: usize,
    /// Files of the bundle that the budget doesn't name.
    pub(crate) without_limit: Vec<PathBuf>,
}

/// An error if `object` has a key that is not in `known`.
fn only(object: &Map<String, Value>, known: &[&str], what: &str) -> Result<(), String> {
    match object.keys().find(|k| !known.contains(&k.as_str())) {
        Some(key) => Err(format!("{what} has the unknown key {key:?}")),
        None => Ok(()),
    }
}

fn limit(entry: &Value, i: usize) -> Result<Limit, String> {
    let object = entry.as_object().ok_or_else(|| format!("files[{i}] is not an object"))?;
    let path = object.get("path").and_then(Value::as_str).ok_or_else(|| format!("files[{i}] has no \"path\""))?;
    only(object, &["path", LIMITS[0], LIMITS[1], LIMITS[2]], path)?;
    let bytes = |key: &str| object.get(key).and_then(Value::as_u64).ok_or_else(|| format!("{path} needs {key:?}, a whole number of bytes"));
    Ok(Limit { path: PathBuf::from(path), raw: bytes(LIMITS[0])?, gzip: bytes(LIMITS[1])?, brotli: bytes(LIMITS[2])? })
}

fn parse(text: &str) -> Result<Vec<Limit>, String> {
    let value: Value = serde_json::from_str(text).map_err(|e| format!("not JSON: {e}"))?;
    let object = value.as_object().ok_or("not a JSON object")?;
    only(object, &["files"], "it")?;
    let entries = object.get("files").and_then(Value::as_array).ok_or("it has no \"files\" list")?;
    if entries.is_empty() {
        return Err("\"files\" is empty, so nothing would be checked".to_string());
    }
    let mut limits: Vec<Limit> = Vec::new();
    for (i, entry) in entries.iter().enumerate() {
        let new = limit(entry, i)?;
        if limits.iter().any(|l| l.path == new.path) {
            return Err(format!("{} is there twice", new.path.display()));
        }
        limits.push(new);
    }
    Ok(limits)
}

impl Budget {
    pub(crate) fn read(file: &Path) -> Result<Self, Failure> {
        let bad = |why: String| Failure::new(Code::BadBudget, format!("cannot use the budget {}: {why}", file.display()));
        let text = fs::read_to_string(file).map_err(|e| bad(e.to_string()))?;
        Ok(Self { file: file.to_path_buf(), limits: parse(&text).map_err(bad)? })
    }

    /// Compares every limit with the bundle's `files`. The error names everything that is wrong, not only the first.
    pub(crate) fn check(self, files: &[Sized]) -> Result<Within, Failure> {
        let mut over = Vec::new();
        let mut missing = Vec::new();
        for limit in &self.limits {
            let path = limit.path.display();
            let Some(file) = files.iter().find(|f| f.path == limit.path) else {
                missing.push(format!("\n  {path}: has a limit, but is not among the compressed files of the bundle"));
                continue;
            };
            for (what, size, most) in [("raw", file.raw, limit.raw), ("gzip", file.gzip, limit.gzip), ("brotli", file.brotli, limit.brotli)]
            {
                if let Some(growth @ 1..) = size.checked_sub(most) {
                    over.push(format!("\n  {path}: {what} {} B, limit {} B, {} B over", grouped(size), grouped(most), grouped(growth)));
                }
            }
        }
        let (code, says) = match (over.is_empty(), missing.is_empty()) {
            (true, true) => {
                let limited = |f: &&Sized| self.limits.iter().any(|l| l.path == f.path);
                let without_limit = files.iter().filter(|f| !limited(f)).map(|f| f.path.clone()).collect();
                return Ok(Within { file: self.file, checked: self.limits.len(), without_limit });
            }
            (false, _) => (Code::OverBudget, "the bundle is over the budget"),
            (true, false) => (Code::BadBudget, "the bundle does not have every file of the budget"),
        };
        over.append(&mut missing);
        Err(Failure::new(code, format!("{says} {}:{}", self.file.display(), over.concat())))
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::time::Duration;

    use super::{Budget, Code, Sized, parse};

    fn sized(path: &str, raw: u64, gzip: u64, brotli: u64) -> Sized {
        Sized { path: PathBuf::from(path), raw, gzip, brotli, gzip_time: Duration::ZERO, brotli_time: Duration::ZERO }
    }

    fn budget(entries: &[(&str, u64, u64, u64)]) -> Budget {
        let entries: Vec<String> = entries
            .iter()
            .map(|(p, r, g, b)| format!("{{\"path\":\"{p}\",\"raw_bytes\":{r},\"gzip_bytes\":{g},\"brotli_bytes\":{b}}}"))
            .collect();
        let limits = parse(&format!("{{\"files\":[{}]}}", entries.join(","))).expect("a good budget");
        Budget { file: PathBuf::from("budget.json"), limits }
    }

    #[test]
    fn a_file_at_its_limit_is_within_it_and_one_byte_more_is_not() {
        let files = [sized("a.wasm", 1000, 100, 10), sized("snippets/b.js", 5, 5, 5)];
        let within = budget(&[("a.wasm", 1000, 100, 10)]).check(&files).expect("within");
        assert_eq!((within.checked, within.without_limit), (1, vec![PathBuf::from("snippets/b.js")]));

        for (limits, says) in [
            ((999, 100, 10), "a.wasm: raw 1,000 B, limit 999 B, 1 B over"),
            ((1000, 99, 10), "a.wasm: gzip 100 B, limit 99 B, 1 B over"),
            ((1000, 100, 9), "a.wasm: brotli 10 B, limit 9 B, 1 B over"),
        ] {
            let failure = budget(&[("a.wasm", limits.0, limits.1, limits.2)]).check(&files).expect_err("over");
            assert_eq!(failure.code, Code::OverBudget as u8);
            assert_eq!(failure.message, format!("the bundle is over the budget budget.json:\n  {says}"));
        }
    }

    #[test]
    fn everything_that_is_wrong_is_named() {
        let files = [sized("a.wasm", 1000, 100, 10), sized("b.js", 50, 5, 5)];
        let failure = budget(&[("gone.js", 1, 1, 1), ("a.wasm", 1, 100, 1), ("b.js", 1, 5, 5)]).check(&files).expect_err("over");
        assert_eq!(failure.code, Code::OverBudget as u8, "a file that grew counts more than one that is gone");
        for says in ["a.wasm: raw", "a.wasm: brotli", "b.js: raw", "gone.js: has a limit"] {
            assert!(failure.message.contains(says), "{says}: {failure}");
        }
        assert!(!failure.message.contains("gzip"), "{failure}");

        let failure = budget(&[("gone.js", 1, 1, 1)]).check(&files).expect_err("missing");
        assert_eq!(failure.code, Code::BadBudget as u8);
    }

    #[test]
    fn a_budget_that_would_leave_something_unchecked_is_an_error() {
        let one = r#"{"path":"a","raw_bytes":1,"gzip_bytes":1,"brotli_bytes":1}"#;
        for (text, says) in [
            (String::new(), "not JSON"),
            ("[]".to_string(), "not a JSON object"),
            ("{}".to_string(), "no \"files\""),
            (r#"{"files":[]}"#.to_string(), "is empty"),
            (r#"{"files":[1]}"#.to_string(), "files[0] is not an object"),
            (r#"{"files":[{"raw_bytes":1}]}"#.to_string(), "files[0] has no \"path\""),
            (format!(r#"{{"files":[{one}],"file":[]}}"#), "unknown key \"file\""),
            (format!(r#"{{"files":[{one},{one}]}}"#), "a is there twice"),
            (format!(r#"{{"files":[{}]}}"#, one.replace("gzip_bytes", "gzip")), "a has the unknown key \"gzip\""),
            (format!(r#"{{"files":[{}]}}"#, one.replace(",\"brotli_bytes\":1", "")), "a needs \"brotli_bytes\""),
            (format!(r#"{{"files":[{}]}}"#, one.replace("\"raw_bytes\":1", "\"raw_bytes\":-1")), "a needs \"raw_bytes\""),
            (format!(r#"{{"files":[{}]}}"#, one.replace("\"raw_bytes\":1", "\"raw_bytes\":\"1\"")), "a needs \"raw_bytes\""),
        ] {
            let why = parse(&text).expect_err(&text);
            assert!(why.contains(says), "{text}: {why}");
        }
    }
}
