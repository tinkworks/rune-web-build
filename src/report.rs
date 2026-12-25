//! What a build or a boot check says: each step's time, and a build's raw and compressed bytes per file, as text or JSON.

use std::fmt::Write as _;
use std::path::PathBuf;
use std::time::Duration;

use serde_json::{Value, json};

use crate::budget::Within;
use crate::compress::Sized;
use crate::tools;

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
    /// `None` when no budget was asked for.
    pub(crate) budget: Option<Within>,
}

/// 13652907 as `13,652,907`.
pub(crate) fn grouped(n: u64) -> String {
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

fn files(n: usize) -> String {
    format!("{n} file{}", if n == 1 { "" } else { "s" })
}

fn secs(d: Duration) -> String {
    format!("{:.2} s", d.as_secs_f64())
}

/// The table of `steps`, one line each.
fn steps_text(steps: &[Step]) -> String {
    let mut s = "\nstep          time      note\n".to_string();
    for step in steps {
        let time = step.time.map_or_else(|| "skipped".to_string(), secs);
        let _ = writeln!(s, "{:<13} {:<9} {}", step.name, time, step.note);
    }
    s
}

fn steps_json(steps: &[Step]) -> Vec<Value> {
    steps
        .iter()
        .map(|s| json!({ "name": s.name, "ran": s.time.is_some(), "seconds": s.time.map(|t| t.as_secs_f64()), "note": s.note }))
        .collect()
}

/// A bundle that started.
pub(crate) struct Booted {
    pub(crate) out: PathBuf,
    /// Whether the page is the bundle's `index.html`, not the tool's.
    pub(crate) own_page: bool,
    /// The time each path had for its first frame.
    pub(crate) limit: Duration,
    /// Of the whole check.
    pub(crate) time: Duration,
    pub(crate) steps: Vec<Step>,
}

impl Booted {
    pub(crate) fn text(&self) -> String {
        let page = if self.own_page { "its index.html" } else { "a page of this tool's, as it has no index.html" };
        format!(
            "booted {} with {page}\n{}\nthe check took {}; the limit for a first frame is {} s\n",
            self.out.display(),
            steps_text(&self.steps),
            secs(self.time),
            self.limit.as_secs()
        )
    }

    pub(crate) fn json(&self) -> Value {
        json!({
            "out": self.out.display().to_string(),
            "own_page": self.own_page,
            "browser": tools::BROWSER_VERSION,
            "limit_seconds": self.limit.as_secs(),
            "seconds": self.time.as_secs_f64(),
            "steps": steps_json(&self.steps),
        })
    }
}

impl Report {
    pub(crate) fn text(&self) -> String {
        let mut s = String::new();
        let _ = writeln!(s, "built {} ({}) into {}", self.package, self.profile, self.out.display());
        s.push_str(&steps_text(&self.steps));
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
        let _ = match &self.budget {
            None => writeln!(s, "\nbudget: not checked, no --budget was given"),
            Some(b) => writeln!(s, "\nbudget: {} within the limits in {}", files(b.checked), b.file.display()),
        };
        for path in self.budget.iter().flat_map(|b| &b.without_limit) {
            let _ = writeln!(s, "no limit for {}", path.display());
        }
        s
    }

    pub(crate) fn json(&self) -> Value {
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
        let budget = self.budget.as_ref().map(|b| {
            json!({
                "file": b.file.display().to_string(),
                "files_checked": b.checked,
                "files_without_limit": b.without_limit.iter().map(|p| p.display().to_string()).collect::<Vec<_>>(),
            })
        });
        json!({
            "package": self.package,
            "profile": self.profile,
            "out": self.out.display().to_string(),
            "wasm_bindgen": self.bindgen_version,
            "module_bytes_before_wasm_opt": self.module_before_opt,
            "module_bytes_after_wasm_opt": self.module_after_opt,
            "steps": steps_json(&self.steps),
            "files": files,
            "budget": budget,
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
