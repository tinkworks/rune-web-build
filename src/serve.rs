//! Serves a bundle to the browser of the boot check, on a free port of this machine only. One thread per request, no
//! kept connections: it is for one page that loads once.

use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::Duration;

use crate::failure::{Code, Failure};

/// An empty page of the same origin, to ask the browser something before the app is loaded.
pub(crate) const BLANK: &str = "/.rune-web-build.blank";
/// No request of a browser for a file is this long.
const MOST_REQUEST_BYTES: u64 = 64 * 1024;

pub(crate) struct Server {
    port: u16,
    shared: Arc<Shared>,
}

struct Shared {
    root: PathBuf,
    /// The page at `/` when the bundle has no `index.html`.
    page: Option<String>,
    /// What was asked for and is not in the bundle.
    missing: Mutex<Vec<String>>,
}

impl Server {
    /// Serves `root` until the process ends.
    pub(crate) fn start(root: &Path, page: Option<String>) -> Result<Self, Failure> {
        let cannot = |e: io::Error| Failure::new(Code::Io, format!("cannot serve {}: {e}", root.display()));
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).map_err(cannot)?;
        let port = listener.local_addr().map_err(cannot)?.port();
        let shared = Arc::new(Shared { root: root.to_path_buf(), page, missing: Mutex::default() });
        let to_threads = Arc::clone(&shared);
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let shared = Arc::clone(&to_threads);
                // A browser that hangs up early is not an error of the bundle.
                thread::spawn(move || drop(shared.answer(&stream)));
            }
        });
        Ok(Self { port, shared })
    }

    pub(crate) fn url(&self, path: &str) -> String {
        format!("http://{}:{}{path}", Ipv4Addr::LOCALHOST, self.port)
    }

    pub(crate) fn missing(&self) -> Vec<String> {
        self.shared.missing.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

impl Shared {
    fn answer(&self, mut stream: &TcpStream) -> io::Result<()> {
        stream.set_read_timeout(Some(Duration::from_secs(10)))?;
        let mut lines = BufReader::new(stream.take(MOST_REQUEST_BYTES)).lines();
        let request = lines.next().transpose()?.unwrap_or_default();
        // To the end of the headers: closing with something unread would cut the answer off.
        for line in lines {
            if line?.is_empty() {
                break;
            }
        }
        let target = request.strip_prefix("GET ").and_then(|r| r.split(' ').next()).unwrap_or_default();
        let found = self.find(target);
        // Browsers ask for the icon by themselves.
        if found.is_none() && target != "/favicon.ico" {
            self.missing.lock().unwrap_or_else(PoisonError::into_inner).push(target.to_string());
        }
        let status = if found.is_some() { "200 OK" } else { "404 Not Found" };
        let (kind, body) = found.unwrap_or(("text/plain", Vec::new()));
        write!(
            stream,
            "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
            body.len()
        )?;
        stream.write_all(&body)
    }

    fn find(&self, target: &str) -> Option<(&'static str, Vec<u8>)> {
        const HTML: &str = "text/html; charset=utf-8";
        if target == BLANK {
            return Some((HTML, b"<!doctype html>".to_vec()));
        }
        let path = file_of(target)?;
        if path.as_os_str().is_empty() {
            return match &self.page {
                Some(page) => Some((HTML, page.clone().into_bytes())),
                None => Some((HTML, fs::read(self.root.join("index.html")).ok()?)),
            };
        }
        let kind = match path.extension().and_then(|e| e.to_str()).unwrap_or_default() {
            "html" => HTML,
            // Browsers refuse a script or a streamed module of another type.
            "js" | "mjs" => "text/javascript; charset=utf-8",
            "wasm" => "application/wasm",
            "json" => "application/json",
            "css" => "text/css; charset=utf-8",
            "svg" => "image/svg+xml",
            _ => "application/octet-stream",
        };
        Some((kind, fs::read(self.root.join(path)).ok()?))
    }
}

/// The path inside the bundle that a request's target names. `None` for one that would lead out of it.
fn file_of(target: &str) -> Option<PathBuf> {
    let path = target.split(['?', '#']).next()?.strip_prefix('/')?;
    let mut bytes = Vec::new();
    let mut rest = path.bytes();
    while let Some(b) = rest.next() {
        bytes.push(if b == b'%' {
            let digits = [rest.next()?, rest.next()?];
            if !digits.iter().all(u8::is_ascii_hexdigit) {
                return None;
            }
            u8::from_str_radix(std::str::from_utf8(&digits).ok()?, 16).ok()?
        } else {
            b
        });
    }
    let path = PathBuf::from(String::from_utf8(bytes).ok()?);
    path.components().all(|c| matches!(c, Component::Normal(_))).then_some(path)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::file_of;

    #[test]
    fn a_target_names_a_file_of_the_bundle() {
        for (target, path) in [
            ("/", ""),
            ("/?a=/../b", ""),
            ("/app_bg.wasm", "app_bg.wasm"),
            ("/snippets/a/inline0.js?v=1", "snippets/a/inline0.js"),
            ("/a%20b%C3%A9.js", "a b\u{e9}.js"),
        ] {
            assert_eq!(file_of(target), Some(PathBuf::from(path)), "{target}");
        }
    }

    #[test]
    fn a_target_that_leads_out_of_the_bundle_names_nothing() {
        for target in ["", "app.js", "/../a", "/a/../../b", "/%2e%2e/a", "/%2Fetc/passwd", "//etc/passwd", "/a%2", "/a%+1", "/%ff"] {
            assert_eq!(file_of(target), None, "{target}");
        }
    }
}
