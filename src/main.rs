//! Builds a Rune app for the browser, checks its size against a budget, and checks that it starts.

mod boot;
mod browser;
mod budget;
mod build;
mod bundle;
mod compress;
mod failure;
mod key;
mod lockfile;
mod report;
mod reuse;
mod serve;
mod snippets;
mod split;
mod tools;
mod track;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant};

use clap::builder::{PathBufValueParser, TypedValueParser};
use clap::{Args, Parser, Subcommand};

use failure::{Code, Failure};
use key::{Ask, Key};
use report::{KeyNote, Report, Step};
use reuse::Made;

#[derive(Parser)]
#[command(name = "rune-web-build", version, about)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Compile a package for the browser, run wasm-bindgen, optionally wasm-opt, then gzip and brotli.
    ///
    /// Run it in the package's workspace: cargo picks that folder's toolchain and Cargo.lock, and may fetch
    /// the crates the lockfile names. The tool never downloads wasm-bindgen, wasm-opt or rune: a missing or wrong one
    /// is an error that says what to install.
    ///
    /// If nothing the build reads has changed since the earlier bundle in `<out>`, that bundle is the answer: nothing
    /// is built, and the report says so.
    ///
    /// The bundle is written to the folder `<out>.partial` and renamed. A build first takes that folder, then
    /// removes the earlier bundle, so one that fails after that leaves no bundle. If it finds that it can't remove
    /// all of the earlier bundle, it removes nothing of it and stops. If another build has the
    /// folder, or if it or `<out>` is something this tool did not write, the build stops and changes nothing; in
    /// the second case an earlier bundle is still there. If the folder is moved, removed or replaced during the
    /// build, the build stops and leaves what is there now. No other path beside `<out>` is used.
    Build(BuildArgs),
    /// Load a bundle in a headless browser and wait for its first frame.
    ///
    /// Serves the folder on this machine only and loads its index.html, or, without one, a page that starts its one
    /// module. It fails if the app panics, throws an error nothing catches, or draws nothing to a canvas within the time
    /// limit. The browser is a pinned release that has to be on PATH; the tool never downloads it. It changes nothing in the folder.
    Boot(BootArgs),
}

#[derive(Args)]
struct BootArgs {
    /// The bundle: the folder `build` wrote with --out
    out: PathBuf,
    /// The way to draw that is tried. The app sees a browser with WebGPU only on the webgpu path
    #[arg(long, value_enum, default_value = "auto")]
    gpu: boot::Gpu,
    /// The most seconds from loading the page to its first frame, for each path
    #[arg(long, value_name = "SECONDS", default_value_t = 30, value_parser = clap::value_parser!(u64).range(1..=3600))]
    timeout: u64,
    /// Print the report as JSON
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
#[expect(clippy::struct_excessive_bools, reason = "each is a flag of the command line")]
struct BuildArgs {
    /// The one package to compile: a name, `name@version`, or another form cargo's `-p` takes, without patterns
    #[arg(short, long, value_parser = one_package)]
    package: String,
    /// Compile this binary instead of the package's library
    #[arg(long)]
    bin: Option<String>,
    /// Cargo features, as `--features`
    #[arg(long)]
    features: Option<String>,
    /// Cargo's `--no-default-features`
    #[arg(long)]
    no_default_features: bool,
    /// The cargo profile. Its settings are the package's own; cargo's `CARGO_PROFILE_*` variables apply
    #[arg(long, default_value = "release")]
    profile: String,
    /// The folder to write the bundle to; replaced only if empty or written by this tool. Not a name that ends
    /// in `.partial`
    #[arg(long, default_value = "target/web", value_parser = PathBufValueParser::new().try_map(out_folder))]
    out: PathBuf,
    /// Run wasm-opt at this level (pinned release; see the README). Off by default, and then it is reported as not run
    #[arg(long, value_name = "LEVEL", default_value = "none", value_parser = ["none", "z", "s", "1", "2", "3", "4"])]
    opt: String,
    /// The file name wasm-bindgen gives its output (default: the module's)
    #[arg(long, value_parser = file_name)]
    name: Option<String>,
    /// Keep the function names in the module (wasm-bindgen's name section; wasm-opt's `-g`)
    #[arg(long)]
    names: bool,
    /// Cut the module into `main` and lazily loaded chunks with `rune split` (Rune's CLI, at the lockfile's revision)
    #[arg(long)]
    split: bool,
    /// Put this in the chunks' names and the manifest's, for a second variant of the same app (Rune's script uses
    /// `webgl`)
    #[arg(long, value_name = "TAG", requires = "split", value_parser = split::chunk_tag)]
    chunk_tag: Option<String>,
    /// Fail if a file of the bundle is larger than this JSON file allows (see the README). Over it leaves no bundle
    #[arg(long, value_name = "FILE")]
    budget: Option<PathBuf>,
    /// Print the report as JSON
    #[arg(long)]
    json: bool,
}

/// `--name` becomes file names inside the bundle, so it is one plain name: no separator, and no leading dot
/// (a hidden file, `..`) or dash (read as an option by wasm-bindgen).
fn file_name(name: &str) -> Result<String, String> {
    if name.is_empty() || name.contains(['/', '\\']) || name.starts_with(['.', '-']) {
        return Err(format!("{name:?} must be one file name: not empty, no / or \\, and not starting with . or -"));
    }
    Ok(name.to_string())
}

/// Cargo's `-p` also takes patterns (`app-*`), which can be several packages; a bundle is of one.
fn one_package(package: &str) -> Result<String, String> {
    if package.contains(['*', '[', ']']) || (package.contains('?') && !package.contains("://")) {
        return Err("name one package, not a pattern".to_string());
    }
    Ok(package.to_string())
}

/// `<out>.partial` is where a build to `<out>` works, so no bundle may have such a name.
fn out_folder(out: PathBuf) -> Result<PathBuf, String> {
    if bundle::is_partial(&out) {
        return Err(format!("a name that ends in {} is for the folder a build works in", bundle::PARTIAL));
    }
    Ok(out)
}

fn build(args: &BuildArgs) -> Result<Report, Failure> {
    let staging = bundle::Staging::begin(&args.out)?;
    let start = Instant::now();
    let ask = ask(args, [staging.out(), staging.dir()].map(Path::to_path_buf));
    let key = Key::read(&ask);
    let earlier = key.as_ref().map_err(String::clone).and_then(|key| reuse::earlier(staging.out(), key));
    let time = start.elapsed();
    let why = match earlier {
        Ok((made, digest)) => {
            let budget = args.budget.as_deref().map(|file| budget::Budget::read(file)?.check(&made.files)).transpose();
            let budget = match budget {
                Ok(budget) => budget,
                // As after any failed build, there is no bundle.
                Err(failure) => return Err(staging.replace()?.abandon(failure)),
            };
            staging.keep_earlier()?;
            return Ok(report(args, KeyNote { digest: Some(digest), time, why: None }, None, made, budget));
        }
        Err(why) => why,
    };
    // Before anything else, so that whatever fails below leaves no earlier bundle that looks like this build's.
    let staging = staging.replace()?;
    match build_in(args, &staging, Before { ask, key, time, why }) {
        Ok(report) => staging.publish().map(|()| report),
        Err(failure) => Err(staging.abandon(failure)),
    }
}

/// What the bundle depends on in `args`. Every flag is named here, so that a new one doesn't compile until it is
/// decided whether it belongs in the key.
fn ask(args: &BuildArgs, own: [PathBuf; 2]) -> Ask<'_> {
    let BuildArgs { package, bin, features, no_default_features, profile, opt, name, names, split, chunk_tag, out: _, budget: _, json: _ } =
        args;
    let optional = |value: &Option<String>| value.as_ref().map_or_else(|| "none".to_string(), |v| format!("={v}"));
    let mut programs = vec!["wasm-bindgen"];
    if opt != "none" {
        programs.push("wasm-opt");
    }
    if *split {
        programs.push("rune");
    }
    Ask {
        package,
        features: features.as_deref(),
        flags: vec![
            ("--package", package.clone()),
            ("--bin", optional(bin)),
            ("--features", optional(features)),
            ("--no-default-features", no_default_features.to_string()),
            ("--profile", profile.clone()),
            ("--opt", opt.clone()),
            ("--name", optional(name)),
            ("--names", names.to_string()),
            ("--split", split.to_string()),
            ("--chunk-tag", optional(chunk_tag)),
        ],
        programs,
        own,
    }
}

/// What is known when it is clear that a build is needed.
struct Before<'a> {
    ask: Ask<'a>,
    key: Result<Key, String>,
    /// The time it took to find the key.
    time: std::time::Duration,
    /// Why the earlier bundle is not the answer.
    why: String,
}

/// The report of a build, or of a bundle that is reused when there are no `steps`.
fn report(args: &BuildArgs, key: KeyNote, steps: Option<Vec<Step>>, made: Made, budget: Option<budget::Within>) -> Report {
    Report {
        package: args.package.clone(),
        profile: args.profile.clone(),
        out: args.out.clone(),
        reused: steps.is_none(),
        key,
        steps: steps.unwrap_or_default(),
        made,
        budget,
    }
}

/// The one `wasm-bindgen` version that `lock`, the text of `path`, pins.
fn locked_bindgen(lock: &str, path: &Path) -> Result<String, Failure> {
    match lockfile::versions_of(lock, "wasm-bindgen").as_slice() {
        [one] => Ok(one.clone()),
        [] => Err(Failure::new(
            Code::NoBindgenInLock,
            format!("{} has no wasm-bindgen: add the crate to the package that is built for the browser", path.display()),
        )),
        many => Err(Failure::new(
            Code::NoBindgenInLock,
            format!("{} pins wasm-bindgen {}: there must be one version", path.display(), many.join(" and ")),
        )),
    }
}

/// Writes the compressed copies of the bundle's files, and the manifest of a split build with its own copies.
fn compress_bundle(staging: &bundle::Staging, split: Option<(&split::Split, serde_json::Value)>) -> Result<Vec<compress::Sized>, Failure> {
    let here = Path::new(".");
    let mut files = staging.inside(|| compress::compress_all(here, &|| staging.check()))?;
    if let Some((split, manifest)) = split {
        // Last, since it holds the sizes of the others' copies.
        let path = split.manifest(manifest, &files)?;
        files.extend(staging.inside(|| compress::compress(here, vec![path], &|| staging.check()))?);
        files.sort_by(|a, b| a.path.cmp(&b.path));
    }
    Ok(files)
}

/// Everything between taking the folder and making it the bundle.
fn build_in(args: &BuildArgs, staging: &bundle::Staging, before: Before) -> Result<Report, Failure> {
    // Before cargo, so that a budget that can't be used doesn't cost a build.
    let budget = args.budget.as_deref().map(budget::Budget::read).transpose()?;
    let lock_path = build::lockfile()?;
    let lock =
        fs::read_to_string(&lock_path).map_err(|e| Failure::new(Code::NoInput, format!("cannot read {}: {e}", lock_path.display())))?;
    let bindgen_version = locked_bindgen(&lock, &lock_path)?;
    tools::check_bindgen(&bindgen_version)?;
    let run_opt = args.opt != "none";
    if run_opt {
        tools::check_wasm_opt()?;
    }
    let rune = if args.split { Some(tools::check_rune(&lock)?) } else { None };

    let mut steps = Vec::new();

    let started = staging.time_of_files()?;
    let start = Instant::now();
    let (wasm, messages) = build::cargo(&build::Compile {
        package: &args.package,
        bin: args.bin.as_deref(),
        features: args.features.as_deref(),
        no_default_features: args.no_default_features,
        profile: &args.profile,
        split: args.split,
    })?;
    steps.push(Step { name: "cargo", time: Some(start.elapsed()), note: format!("{} for {}", args.package, build::TARGET) });

    let name = args
        .name
        .clone()
        .or_else(|| wasm.file_stem().map(|s| s.to_string_lossy().into_owned()))
        .unwrap_or_else(|| args.package.replace('-', "_"));
    file_name(&name).map_err(|e| Failure::new(Code::BindgenFailed, format!("the module's name: {e}")))?;

    let split = if let Some((rune, version)) = &rune {
        let start = Instant::now();
        let split = split::Split::cut(rune, staging, &wasm, args.chunk_tag.as_deref())?;
        steps.push(Step { name: "rune split", time: Some(start.elapsed()), note: version.clone() });
        Some(split)
    } else {
        None
    };

    let start = Instant::now();
    let module = build::bindgen(&split.as_ref().map_or(wasm, split::Split::main), staging, &name, args.names, args.split)?;
    steps.push(Step { name: "wasm-bindgen", time: Some(start.elapsed()), note: format!("{bindgen_version}, the lockfile's") });

    if let Some(split) = &split {
        split.tidy(&name, args.names)?;
    }
    let module_before_opt = size(&module)?;
    if run_opt {
        let start = Instant::now();
        build::wasm_opt(&module, staging, &args.opt, args.names)?;
        for chunk in split.iter().flat_map(split::Split::chunks) {
            build::wasm_opt(&chunk, staging, &args.opt, args.names)?;
        }
        steps.push(Step {
            name: "wasm-opt",
            time: Some(start.elapsed()),
            note: format!("-O{} at release {}", args.opt, tools::WASM_OPT_VERSION),
        });
    } else {
        steps.push(Step { name: "wasm-opt", time: None, note: "did not run: --opt is none".to_string() });
    }
    let module_after_opt = size(&module)?;

    let module_name = format!("{name}_bg.wasm");
    let manifest = match &split {
        Some(split) => {
            let start = Instant::now();
            let manifest = split.finalize(&module_name)?;
            steps.push(Step { name: "rune finalize", time: Some(start.elapsed()), note: "names the chunks after their bytes".to_string() });
            Some(manifest)
        }
        None => None,
    };

    let start = Instant::now();
    let files = compress_bundle(staging, split.as_ref().zip(manifest))?;
    let busy = |pick: fn(&compress::Sized) -> std::time::Duration| files.iter().map(pick).sum::<std::time::Duration>();
    steps.push(Step {
        name: "compress",
        time: Some(start.elapsed()),
        note: format!(
            "gzip 9 and brotli 11 side by side; work: gzip {:.2} s, brotli {:.2} s",
            busy(|f| f.gzip_time).as_secs_f64(),
            busy(|f| f.brotli_time).as_secs_f64()
        ),
    });

    if !files.iter().any(|f| f.path == Path::new(&module_name)) {
        return Err(Failure::new(Code::BindgenFailed, format!("{module_name} is not among the compressed files of the bundle")));
    }
    let budget = budget.map(|b| b.check(&files)).transpose()?;
    let made = Made { bindgen_version, module_before_opt, module_after_opt, files };
    let start = Instant::now();
    let inputs = before.key.and_then(|key| {
        let after = Key::read(&before.ask)?;
        let key = reuse::still(key, &after)?;
        let tracked = track::tracked(&messages, &key, &after.left_out, started)?;
        Ok((key.inputs, tracked))
    });
    let (digest, why) = match inputs {
        Ok((inputs, tracked)) => (Some(reuse::record(staging, &inputs, &tracked, &made)?), before.why),
        Err(why) => (None, why),
    };
    let key = KeyNote { digest, time: before.time + start.elapsed(), why: Some(why) };
    Ok(report(args, key, Some(steps), made, budget))
}

fn size(path: &std::path::Path) -> Result<u64, Failure> {
    fs::metadata(path).map(|m| m.len()).map_err(|e| Failure::new(Code::Io, format!("cannot read {}: {e}", path.display())))
}

/// The report of a command that did what it says.
fn run(command: &Command) -> Result<String, Failure> {
    let (json, text) = match command {
        Command::Build(args) => {
            let report = build(args)?;
            (args.json.then(|| report.json()), report.text())
        }
        Command::Boot(args) => {
            let booted = boot::boot(&args.out, args.gpu, Duration::from_secs(args.timeout))?;
            (args.json.then(|| booted.json()), booted.text())
        }
    };
    Ok(json.map_or(text, |json| format!("{json:#}\n")))
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let Some(command) = cli.command else {
        eprintln!("rune-web-build: no command was given, so nothing was done (try `--help`)");
        return ExitCode::from(Code::NoAnswer as u8);
    };
    match run(&command) {
        Ok(report) => {
            print!("{report}");
            ExitCode::SUCCESS
        }
        Err(failure) => {
            eprintln!("rune-web-build: {failure}");
            ExitCode::from(failure.code)
        }
    }
}
