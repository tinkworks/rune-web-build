//! The headless browser of the boot check, driven over its debugging pipe (Chrome's `DevTools` protocol: JSON messages that
//! end in a zero byte).
//!
//! The browser reads that pipe on descriptor 3 and writes it on 4, which the standard library can't give a child.
//! `sh` can: it moves its own input and output there and becomes the browser. No port is opened, and the browser ends by
//! itself when the pipe closes, so one whose tool was killed doesn't stay.

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::failure::{Code, Failure};
use crate::tools;

const FLAGS: &[&str] = &[
    "--remote-debugging-pipe",
    // Containers, root and Ubuntu's defaults don't allow the sandbox. The page is the user's own build.
    "--no-sandbox",
    // A container's /dev/shm is often too small for a page like this.
    "--disable-dev-shm-usage",
    // WebGL2 in software, so that every machine gives the same answer.
    "--use-angle=swiftshader",
    "--enable-unsafe-swiftshader",
    // On Linux WebGPU is behind this.
    "--enable-unsafe-webgpu",
    // There it also needs Vulkan to hand a canvas its texture: without it the device is lost at the first one. All of it in
    // software, as WebGL2.
    #[cfg(target_os = "linux")]
    "--enable-features=Vulkan",
    #[cfg(target_os = "linux")]
    "--use-vulkan=swiftshader",
    #[cfg(target_os = "linux")]
    "--use-webgpu-adapter=swiftshader",
    // Nothing but this machine: an app that starts only with the network's help would make this check depend on it.
    "--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE 127.0.0.1",
    "--no-proxy-server",
    "--disable-background-networking",
];
/// How many of the last lines the browser wrote to its standard error a failure shows.
const LAST_LINES: usize = 10;
/// How long the browser gets to end by itself.
const END: Duration = Duration::from_secs(5);

pub(crate) struct Browser {
    child: Child,
    /// `None` once it was told to end.
    input: Option<ChildStdin>,
    /// Closed when the browser is gone.
    messages: Receiver<Value>,
    /// The last lines of its standard error, sent when every process of the browser has closed it.
    last_words: Receiver<String>,
    /// Events that came while a call waited for its answer.
    early: VecDeque<Value>,
    calls: u64,
}

fn failed(what: impl Into<String>) -> Failure {
    Failure::new(Code::BrowserFailed, what)
}

impl Browser {
    pub(crate) fn start() -> Result<Self, Failure> {
        let mut child = Command::new("/bin/sh")
            .args(["-c", "exec \"$@\" 3<&0 4>&1 </dev/null >/dev/null", "sh", tools::BROWSER])
            .args(FLAGS)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| failed(format!("cannot run {}: {e}", tools::BROWSER)))?;
        let (to_messages, messages) = mpsc::channel();
        if let Some(output) = child.stdout.take() {
            thread::spawn(move || {
                for message in BufReader::new(output).split(0).map_while(Result::ok) {
                    let Ok(message) = serde_json::from_slice(&message) else { continue };
                    if to_messages.send(message).is_err() {
                        break;
                    }
                }
            });
        }
        let (to_last_words, last_words) = mpsc::channel();
        if let Some(errors) = child.stderr.take() {
            thread::spawn(move || {
                let mut last = VecDeque::new();
                for line in BufReader::new(errors).split(b'\n').map_while(Result::ok) {
                    if last.len() == LAST_LINES {
                        last.pop_front();
                    }
                    last.push_back(format!("\n  {}", String::from_utf8_lossy(&line)));
                }
                to_last_words.send(last.into_iter().collect())
            });
        }
        Ok(Self { input: child.stdin.take(), child, messages, last_words, early: VecDeque::new(), calls: 0 })
    }

    fn ended(&mut self) -> Failure {
        self.input = None;
        let said = self.last_words.recv_timeout(END).unwrap_or_default();
        failed(format!("{} ended before the check was done{}{said}", tools::BROWSER, if said.is_empty() { "" } else { ":" }))
    }

    /// Sends a command, to the page `session` or to the browser itself, and returns the id its answer will have.
    pub(crate) fn send(&mut self, session: Option<&str>, method: &str, params: Value) -> Result<u64, Failure> {
        self.calls += 1;
        let mut message = json!({ "id": self.calls, "method": method, "params": params });
        if let Some(session) = session {
            message["sessionId"] = session.into();
        }
        let sent = self.input.as_mut().is_some_and(|input| input.write_all(format!("{message}\0").as_bytes()).is_ok());
        if sent { Ok(self.calls) } else { Err(self.ended()) }
    }

    fn receive(&mut self, until: Instant) -> Result<Option<Value>, Failure> {
        match self.messages.recv_timeout(until.saturating_duration_since(Instant::now())) {
            Ok(message) => Ok(Some(message)),
            Err(RecvTimeoutError::Timeout) => Ok(None),
            Err(RecvTimeoutError::Disconnected) => Err(self.ended()),
        }
    }

    /// The next message, or `None` when there is none until `until`.
    pub(crate) fn next(&mut self, until: Instant) -> Result<Option<Value>, Failure> {
        match self.early.pop_front() {
            Some(message) => Ok(Some(message)),
            None => self.receive(until),
        }
    }

    /// Sends a command and waits for its result.
    pub(crate) fn call(&mut self, session: Option<&str>, method: &str, params: Value, until: Instant) -> Result<Value, Failure> {
        let id = self.send(session, method, params)?;
        loop {
            let Some(mut message) = self.receive(until)? else {
                return Err(failed(format!("{} did not answer {method} in time", tools::BROWSER)));
            };
            if message["id"] != id {
                self.early.push_back(message);
            } else if let Some(error) = message.get("error") {
                return Err(failed(format!("{} refused {method}: {}", tools::BROWSER, error["message"])));
            } else {
                return Ok(message["result"].take());
            }
        }
    }
}

/// Ends the browser on every way out, and waits for all of its processes.
impl Drop for Browser {
    fn drop(&mut self) {
        if self.input.is_some() {
            let _ = self.send(None, "Browser.close", json!({}));
            self.input = None;
            let _ = self.last_words.recv_timeout(END);
        }
        // For one that didn't end; nothing for one that did.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
