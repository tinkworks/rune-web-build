//! What a build or a boot check says: each step's time, and a build's raw and compressed bytes per file, as text or JSON.

use std::fmt::Write as _;
use std::path::PathBuf;
use std::time::Duration;

use serde_json::{Value, json};

use crate::budget::Within;
use crate::reuse::Made;
use crate::tools;

pub(crate) struct Step {
    pub(crate) name: &'static str,
    /// `None` when the step did not run; `note` says why.
    pub(crate) time: Option<Duration>,
    pub(crate) note: String,
}

/// The key of the build, and what came of it.
pub(crate) struct KeyNote {
    /// `None` when there is none, so that the next build can't answer from this one.
    pub(crate) digest: Option<String>,
    /// The time to find it, and for a reused bundle to check that too.
    pub(crate) time: Duration,
    /// Why this was built and not reused; when there is no digest, why the next one can't be.
    pub(crate) why: Option<String>,
}

pub(crate) struct Report {
    pub(crate) package: String,
    pub(crate) profile: String,
    pub(crate) out: PathBuf,
    /// The earlier bundle is the answer: no step ran.
    pub(crate) reused: bool,
    pub(crate) key: KeyNote,
    pub(crate) steps: Vec<Step>,
    pub(crate) made: Made,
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
        let (package, profile, out) = (&self.package, &self.profile, self.out.display());
        let took = secs(self.key.time);
        let _ = if self.reused {
            writeln!(s, "reused the earlier bundle of {package} ({profile}) in {out}: nothing the build reads has changed")
        } else {
            writeln!(s, "built {package} ({profile}) into {out}")
        };
        let _ = match (&self.key.digest, &self.key.why) {
            (Some(digest), Some(why)) => writeln!(s, "key: {digest} ({took}); {why}"),
            (Some(digest), None) => writeln!(s, "key: {digest} ({took})"),
            (None, why) => {
                writeln!(s, "key: none, so the next build can't reuse this one: {}", why.as_deref().unwrap_or("no reason known"))
            }
        };
        if !self.reused {
            s.push_str(&steps_text(&self.steps));
        }
        let _ = writeln!(s, "\nfile                              raw B          gzip B        brotli B");
        for f in &self.made.files {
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
        let time = |t: Duration| (!self.reused).then_some(t.as_secs_f64());
        let files: Vec<Value> = self
            .made
            .files
            .iter()
            .map(|f| {
                json!({
                    "path": f.path.display().to_string(),
                    "raw_bytes": f.raw,
                    "gzip_bytes": f.gzip,
                    "brotli_bytes": f.brotli,
                    "gzip_seconds": time(f.gzip_time),
                    "brotli_seconds": time(f.brotli_time),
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
            "reused": self.reused,
            "key": { "digest": self.key.digest, "seconds": self.key.time.as_secs_f64(), "why": self.key.why },
            "wasm_bindgen": self.made.bindgen_version,
            "module_bytes_before_wasm_opt": self.made.module_before_opt,
            "module_bytes_after_wasm_opt": self.made.module_after_opt,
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
