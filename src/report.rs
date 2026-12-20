//! What a build says: each step's time, and raw and compressed bytes per file, as text or JSON.

use std::fmt::Write as _;
use std::path::PathBuf;
use std::time::Duration;

use serde_json::{Value, json};

use crate::compress::Sized;

pub(crate) struct Step {
    pub(crate) name: &'static str,
    /// `None` when the step did not run; `note` says why.
    pub(crate) time: Option<Duration>,
    pub(crate) note: String,
}

pub(crate) struct Report {
    pub(crate) package: String,
    pub(crate) profile: String,
    pub(crate) out: PathBuf,
    pub(crate) bindgen_version: String,
    pub(crate) steps: Vec<Step>,
    /// The module's bytes as wasm-bindgen wrote it, and after wasm-opt (equal when it didn't run).
    pub(crate) module_before_opt: u64,
    pub(crate) module_after_opt: u64,
    pub(crate) files: Vec<Sized>,
}

/// 13652907 as `13,652,907`.
fn grouped(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

fn secs(d: Duration) -> String {
    format!("{:.2} s", d.as_secs_f64())
}

impl Report {
    pub(crate) fn text(&self) -> String {
        let mut s = String::new();
        let _ = writeln!(s, "built {} ({}) into {}", self.package, self.profile, self.out.display());
        let _ = writeln!(s, "\nstep          time      note");
        for step in &self.steps {
            let time = step.time.map_or_else(|| "skipped".to_string(), secs);
            let _ = writeln!(s, "{:<13} {:<9} {}", step.name, time, step.note);
        }
        let _ = writeln!(s, "\nfile                              raw B          gzip B        brotli B");
        for f in &self.files {
            let _ = writeln!(
                s,
                "{:<30} {:>12} {:>15} {:>15}",
                f.path.display().to_string(),
                grouped(f.raw),
                grouped(f.gzip),
                grouped(f.brotli)
            );
        }
        s
    }

    pub(crate) fn json(&self) -> Value {
        let steps: Vec<Value> = self
            .steps
            .iter()
            .map(|s| json!({ "name": s.name, "ran": s.time.is_some(), "seconds": s.time.map(|t| t.as_secs_f64()), "note": s.note }))
            .collect();
        let files: Vec<Value> = self
            .files
            .iter()
            .map(|f| {
                json!({
                    "path": f.path.display().to_string(),
                    "raw_bytes": f.raw,
                    "gzip_bytes": f.gzip,
                    "brotli_bytes": f.brotli,
                    "gzip_seconds": f.gzip_time.as_secs_f64(),
                    "brotli_seconds": f.brotli_time.as_secs_f64(),
                })
            })
            .collect();
        json!({
            "package": self.package,
            "profile": self.profile,
            "out": self.out.display().to_string(),
            "wasm_bindgen": self.bindgen_version,
            "module_bytes_before_wasm_opt": self.module_before_opt,
            "module_bytes_after_wasm_opt": self.module_after_opt,
            "steps": steps,
            "files": files,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::grouped;

    #[test]
    fn groups_thousands() {
        assert_eq!(grouped(0), "0");
        assert_eq!(grouped(999), "999");
        assert_eq!(grouped(1_000), "1,000");
        assert_eq!(grouped(13_652_907), "13,652,907");
    }
}
