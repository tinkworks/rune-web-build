//! The boot check: serves a bundle, loads it in the pinned headless browser, and waits for the first frame.
//!
//! The page is loaded once without WebGPU, so that the app takes its WebGL2 path, and once more with it where the
//! browser finds an adapter. `frame.js` tells when something was drawn. Before that, each of these is a failure: a
//! panic message in the console, an error or a rejected promise that nothing caught (what a panic is without a
//! message), a page that crashed, and the time limit. The limit is a point in time that this process waits for, so a page that
//! never gives control back meets it too.

use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::browser::Browser;
use crate::failure::{Code, Failure};
use crate::report::{Booted, Step};
use crate::serve::{BLANK, Server};
use crate::tools;

/// How long the browser itself may take, for its start and for each answer that needs nothing of the app.
const BROWSER_LIMIT: Duration = Duration::from_secs(30);
const BINDING: &str = "runeWebBuildFrame";
const WATCH: &str = include_str!("frame.js");
/// An app without WebGPU in its browser: the property is gone, as in one that never had it.
const WITHOUT_WEBGPU: &str = "delete Navigator.prototype.gpu;";
/// The most characters of what the page said that a failure shows.
const MOST_SAID: usize = 2000;

#[derive(Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub(crate) enum Gpu {
    /// WebGL2, then WebGPU if the machine has it
    Auto,
    /// Only WebGL2
    Webgl2,
    /// Only WebGPU; an error if the machine doesn't have it
    Webgpu,
}

/// What an event of the page means for the check.
#[derive(Debug, PartialEq, Eq)]
enum Event {
    /// The first frame, and what drew it.
    Frame(String),
    /// The app won't start; why.
    Failed(String),
    /// An error in the console that is no panic. Told if there is no frame.
    Said(String),
    Other,
}

fn read(event: &Value) -> Event {
    let params = &event["params"];
    let text = |v: &Value| v.as_str().unwrap_or_default().to_string();
    match event["method"].as_str().unwrap_or_default() {
        "Runtime.bindingCalled" if params["name"] == BINDING => Event::Frame(text(&params["payload"])),
        "Runtime.exceptionThrown" => {
            let details = &params["exceptionDetails"];
            let thrown = &details["exception"];
            // An error has a description, a thrown string a value.
            let what = [&thrown["description"], &thrown["value"], &details["text"]].into_iter().find_map(Value::as_str);
            Event::Failed(format!("an error nothing caught: {}", what.unwrap_or("unknown")))
        }
        "Runtime.consoleAPICalled" if params["type"] == "error" => {
            let args = params["args"].as_array().into_iter().flatten();
            let said: Vec<String> = args
                .map(|a| a["value"].as_str().or(a["description"].as_str()).map_or_else(|| a["value"].to_string(), String::from))
                .collect();
            let said = said.join(" ");
            // How the message of every Rust panic starts, if the app has a hook that shows it.
            if said.contains("panicked at") { Event::Failed(said) } else { Event::Said(said) }
        }
        "Inspector.targetCrashed" => Event::Failed("the page crashed".to_string()),
        _ => Event::Other,
    }
}

/// The page for a bundle without an `index.html`: it starts the one module there is. `None` when it has one.
fn page(out: &Path) -> Result<Option<String>, Failure> {
    let no_bundle = |why: String| Failure::new(Code::NoBundle, format!("cannot boot {}: {why}", out.display()));
    let mut modules = Vec::new();
    for entry in fs::read_dir(out).map_err(|e| no_bundle(e.to_string()))? {
        let name = entry.map_err(|e| no_bundle(e.to_string()))?.file_name();
        if name == "index.html" {
            return Ok(None);
        }
        if let Some(module) = name.to_str().and_then(|n| n.strip_suffix("_bg.wasm"))
            && out.join(format!("{module}.js")).is_file()
        {
            modules.push(module.to_string());
        }
    }
    modules.sort();
    match modules.as_slice() {
        [module] => {
            let name = Value::from(module.as_str()).to_string().replace('<', "\\u003c");
            Ok(Some(format!(
                "<!doctype html><meta charset=\"utf-8\"><title>boot</title><body><script type=\"module\">
const app = await import(\"./\" + encodeURIComponent({name}) + \".js\");
await app.default();
</script>"
            )))
        }
        [] => Err(no_bundle("it has no index.html and no NAME.js with a NAME_bg.wasm, so it is not a bundle".to_string())),
        many => {
            Err(no_bundle(format!("it has no index.html and {} modules ({}), so which to start is unknown", many.len(), many.join(", "))))
        }
    }
}

fn shortened(text: &str) -> &str {
    text.char_indices().nth(MOST_SAID).map_or(text, |(end, _)| &text[..end])
}

/// A page of its own profile, so that nothing is left from the one before.
struct Page {
    context: Value,
    session: String,
}

impl Page {
    fn open(browser: &mut Browser, until: Instant) -> Result<Self, Failure> {
        let context = browser.call(None, "Target.createBrowserContext", json!({}), until)?["browserContextId"].take();
        let target =
            browser.call(None, "Target.createTarget", json!({ "url": "about:blank", "browserContextId": context }), until)?["targetId"]
                .take();
        let attached = browser.call(None, "Target.attachToTarget", json!({ "targetId": target, "flatten": true }), until)?;
        let session = attached["sessionId"].as_str().unwrap_or_default().to_string();
        for domain in ["Page.enable", "Runtime.enable", "Inspector.enable"] {
            browser.call(Some(&session), domain, json!({}), until)?;
        }
        Ok(Self { context, session })
    }

    fn close(self, browser: &mut Browser, until: Instant) -> Result<(), Failure> {
        browser.call(None, "Target.disposeBrowserContext", json!({ "browserContextId": self.context }), until).map(drop)
    }
}

/// Whether the browser finds a WebGPU adapter. Only a page from a server may ask.
fn has_webgpu(browser: &mut Browser, server: &Server) -> Result<bool, Failure> {
    let until = Instant::now() + BROWSER_LIMIT;
    let page = Page::open(browser, until)?;
    browser.call(Some(&page.session), "Page.navigate", json!({ "url": server.url(BLANK) }), until)?;
    let ask = json!({ "expression": "navigator.gpu?.requestAdapter().then((a) => !!a)", "awaitPromise": true, "returnByValue": true });
    let answer = browser.call(Some(&page.session), "Runtime.evaluate", ask, until)?;
    page.close(browser, until)?;
    Ok(answer["result"]["value"] == true)
}

/// Loads the app and waits for its first frame. Returns what drew it and how long it took.
fn first_frame(browser: &mut Browser, server: &Server, path: &str, webgpu: bool, limit: Duration) -> Result<(String, Duration), Failure> {
    let until = Instant::now() + BROWSER_LIMIT;
    let page = Page::open(browser, until)?;
    let session = Some(page.session.as_str());
    browser.call(session, "Runtime.addBinding", json!({ "name": BINDING }), until)?;
    let script = if webgpu { WATCH.to_string() } else { format!("{WITHOUT_WEBGPU}\n{WATCH}") };
    browser.call(session, "Page.addScriptToEvaluateOnNewDocument", json!({ "source": script }), until)?;

    let start = Instant::now();
    let until = start + limit;
    browser.send(session, "Page.navigate", json!({ "url": server.url("/") }))?;
    let mut said = Vec::new();
    // What the page said, and what it asked for in vain: the likely reasons.
    let because = |said: &[String]| {
        let mut why = String::new();
        if !said.is_empty() {
            why.push_str(&format!("\nerrors in the console:\n{}", shortened(&said.join("\n"))));
        }
        let missing = server.missing();
        if !missing.is_empty() {
            why.push_str(&format!("\nnot in the bundle: {}", shortened(&missing.join(", "))));
        }
        why
    };
    loop {
        let Some(event) = browser.next(until)? else {
            return Err(Failure::new(
                Code::NoFrame,
                format!(
                    "no first frame within {} s on the {path} path: nothing was drawn to a canvas in the page{}",
                    limit.as_secs(),
                    because(&said)
                ),
            ));
        };
        if event["sessionId"] != page.session.as_str() {
            continue;
        }
        match read(&event) {
            Event::Frame(api) => {
                let time = start.elapsed();
                page.close(browser, Instant::now() + BROWSER_LIMIT)?;
                return Ok((api, time));
            }
            Event::Failed(why) => {
                return Err(Failure::new(
                    Code::Panicked,
                    format!("the app did not start on the {path} path: {}{}", shortened(&why), because(&said)),
                ));
            }
            Event::Said(text) => said.push(text),
            Event::Other => {}
        }
    }
}

pub(crate) fn boot(out: &Path, gpu: Gpu, limit: Duration) -> Result<Booted, Failure> {
    let start = Instant::now();
    let page = page(out)?;
    tools::check_browser()?;
    let own_page = page.is_none();
    let server = Server::start(out, page)?;

    let mut steps = Vec::new();
    let started = Instant::now();
    let mut browser = Browser::start()?;
    browser.call(None, "Browser.getVersion", json!({}), started + BROWSER_LIMIT)?;
    steps.push(Step { name: "browser", time: Some(started.elapsed()), note: format!("{} {}", tools::BROWSER, tools::BROWSER_VERSION) });

    if gpu == Gpu::Webgpu {
        steps.push(Step { name: "webgl2", time: None, note: "did not run: --gpu is webgpu".to_string() });
    } else {
        let (_, time) = first_frame(&mut browser, &server, "webgl2", false, limit)?;
        steps.push(Step { name: "webgl2", time: Some(time), note: "to the first frame, drawn in software".to_string() });
    }
    let without = match gpu {
        Gpu::Webgl2 => Some("--gpu is webgl2"),
        _ if has_webgpu(&mut browser, &server)? => None,
        Gpu::Auto => Some("the browser finds no WebGPU adapter on this machine"),
        Gpu::Webgpu => {
            return Err(Failure::new(Code::NoWebgpu, "--gpu is webgpu, and the browser finds no WebGPU adapter on this machine"));
        }
    };
    if let Some(why) = without {
        steps.push(Step { name: "webgpu", time: None, note: format!("did not run: {why}") });
    } else {
        let (api, time) = first_frame(&mut browser, &server, "webgpu", true, limit)?;
        if gpu == Gpu::Webgpu && api != "webgpu" {
            return Err(Failure::new(Code::NoFrame, format!("--gpu is webgpu, and the app drew its first frame with {api}")));
        }
        steps.push(Step { name: "webgpu", time: Some(time), note: format!("to the first frame, drawn with {api}") });
    }
    drop(browser);
    Ok(Booted { out: out.to_path_buf(), own_page, limit, time: start.elapsed(), steps })
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::{BINDING, Event, MOST_SAID, read, shortened};

    fn event(method: &str, params: Value) -> Event {
        read(&json!({ "method": method, "params": params }))
    }

    #[test]
    fn a_panic_an_uncaught_error_and_a_crash_are_failures() {
        let panic = json!({ "type": "error", "args": [{ "type": "string", "value": "panicked at src/lib.rs:1:1:\nboom" }] });
        assert_eq!(event("Runtime.consoleAPICalled", panic), Event::Failed("panicked at src/lib.rs:1:1:\nboom".to_string()));
        for (details, says) in [
            (json!({ "text": "Uncaught", "exception": { "description": "RuntimeError: unreachable" } }), "RuntimeError: unreachable"),
            (json!({ "text": "Uncaught (in promise)", "exception": { "type": "string", "value": "no" } }), "no"),
            (json!({ "text": "Uncaught SyntaxError" }), "Uncaught SyntaxError"),
        ] {
            let failed = event("Runtime.exceptionThrown", json!({ "exceptionDetails": details }));
            assert_eq!(failed, Event::Failed(format!("an error nothing caught: {says}")));
        }
        assert!(matches!(event("Inspector.targetCrashed", json!({})), Event::Failed(_)));
    }

    #[test]
    fn other_console_messages_are_no_failure() {
        let args = json!([{ "type": "string", "value": "lost" }, { "type": "number", "value": 3 }, { "description": "Error: x" }]);
        let said = event("Runtime.consoleAPICalled", json!({ "type": "error", "args": args }));
        assert_eq!(said, Event::Said("lost 3 Error: x".to_string()));
        let log = json!({ "type": "log", "args": [{ "value": "panicked at" }] });
        assert_eq!(event("Runtime.consoleAPICalled", log), Event::Other);
    }

    #[test]
    fn only_this_tools_binding_is_a_frame() {
        assert_eq!(event("Runtime.bindingCalled", json!({ "name": BINDING, "payload": "webgl2" })), Event::Frame("webgl2".to_string()));
        assert_eq!(event("Runtime.bindingCalled", json!({ "name": "other", "payload": "webgl2" })), Event::Other);
    }

    #[test]
    fn long_text_is_cut_between_characters() {
        assert_eq!(shortened("kurz"), "kurz");
        assert_eq!(shortened(&"\u{e9}".repeat(MOST_SAID + 1)), "\u{e9}".repeat(MOST_SAID));
    }
}
