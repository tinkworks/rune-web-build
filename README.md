# rune-web-build

Builds a Rune app for the browser, checks its size against a budget, and checks that it starts.

**Status:** `build` works: it compiles a package for the browser, runs `wasm-bindgen`, optionally `wasm-opt` and Rune's
`rune split`, writes gzip and Brotli copies, and checks a size budget. If nothing it reads has changed, the earlier bundle is the
answer. `boot` works: it starts a bundle in a headless browser and waits for the first frame. What is left is in [AGENTS.md](AGENTS.md).

## What it will answer

A [Rune](https://github.com/anomalyco/rune) app's browser build is several steps: compile to WebAssembly, run
`wasm-bindgen`, shrink the result, compress it, and find out whether it starts. rune-web-build will do them in one
command and say:

- whether the build worked, with the `wasm-bindgen` version the lockfile pins, and refuse any other;
- how large the module is, raw and compressed, and what grew past the budget;
- whether the page starts in a headless browser and draws a first frame;
- how long each step took;
- whether nothing it reads changed, so the earlier bundle is still the answer.

It builds for the browser only. It will not judge what the page looks like: that is a comparison of pictures.

## Build a tool

```bash
cargo build --release
```

## Use

Run it in the package's workspace, so cargo picks that folder's `rust-toolchain.toml` and `Cargo.lock`:

```bash
cd app
rune-web-build build -p mek-app --out target/web --json
```

- It runs `cargo build --locked --target wasm32-unknown-unknown` for the package's library (`--bin NAME` for a binary), with
  cargo's output shown and its exit code kept. The profile is the package's own (`--profile`, default `release`); cargo's
  `CARGO_PROFILE_*` and `RUSTFLAGS` variables apply as they do for cargo.
- It then runs `wasm-bindgen --target web` of exactly the version `Cargo.lock` pins, checked before cargo starts. It
  never downloads `wasm-bindgen`, `wasm-opt` or `rune`: a missing or wrong one is an error that says what to install (cargo
  itself may fetch the crates the lockfile names).
- `--opt z|s|1|2|3|4` runs `wasm-opt` at that level, with the feature flags mek's `web-build.sh` gives it. It is off by
  default (mek measured `-Oz` making Brotli larger) and the report says it did not run. The accepted release is
  `version_126`, the one mek's measurements used; another one is an error.
- `--split` cuts the module into `main` and the chunks of the app's split points, with `rune split`; see
  [below](#split-builds).
- gzip (level 9) and Brotli (quality 11) copies of every `.wasm`, `.js`, `.json` and `.ttf` are written beside the
  file, in parallel on every core. These are mek's levels.
- The report, as text or `--json`, has each step's time and, per file, raw, gzip and Brotli bytes and the time each
  copy took.
- `--budget FILE` checks each file's size against a limit: see [Size budget](#size-budget).
- The module is the artifact cargo reports for the package asked for with `-p`: its `cdylib` library, or the binary named by
  `--bin`. A wasm file built for a dependency, or for another target of the package, is never taken for it. `--name`
  must be one file name (no `/` or `\`, not starting with `.` or `-`); the module has to be among the compressed files.
- `-p` takes what cargo's `-p` takes (`app`, `app@0.1.0`, a package URL) except a pattern, which can be several packages.
- If nothing the build reads has changed since the bundle in `<out>` was built, that bundle is the answer: see [Reuse](#reuse).
- The bundle is written to `<out>.partial` and renamed to `<out>` when everything is done. Once the build has that folder and
  the earlier bundle is not the answer, that bundle is removed before anything else is checked, so a build that fails after
  that leaves no folder and no old bundle that looks new. A usage error (exit 2) happens before anything is touched.

### Split builds

```bash
rune-web-build build -p mek-app --name app --split --out target/web
rune-web-build build -p mek-app --name app-webgl --split --chunk-tag webgl --features rune/webgl --out target/web-webgl
```

- `--split` does what Rune's `scripts/web-build.sh --split` does to the module: cargo with the flags `rune split` needs,
  `rune split`, `wasm-bindgen` on `main` alone, the snippet folders named by content, function names removed (unless
  `--names`), `wasm-opt` on each file if
  `--opt` asks for it, and `rune split --finalize-manifest`. The bundle gets the chunks and `split-manifest.json`.
- `rune` is Rune's CLI, taken from `PATH`. It has to be of the revision `Cargo.lock` pins, checked before cargo starts (not
  checked when the lockfile has Rune from a path; the report then says so).
- Each file is compressed once. The Brotli sizes in the manifest are those of the `.br` copies.
- `--chunk-tag TAG` is for a second variant of the same app: it goes into the chunks' names, and the manifest is
  `split-manifest-TAG.json`. One build makes one variant.
- The profile is still the package's own: Rune's script sets a size preset, this tool doesn't. To get the script's bytes,
  set the variables under [Measured](#measured).
- The flags go after your own in `CARGO_ENCODED_RUSTFLAGS` if that is set, else in `RUSTFLAGS`. As always when one of these is
  set, cargo then ignores `rustflags` in its config files.
- It doesn't write the rest of what Rune's script does: the page, `chunk-loader.js`, `loader.js`, the fonts and other side
  assets, and `releaseInstance()` in the glue.

### Size budget

`--budget FILE` reads a JSON file, meant to be checked in, with the most bytes each file of the bundle may have:

```json
{
  "files": [
    { "path": "app_bg.wasm", "raw_bytes": 14100000, "gzip_bytes": 5500000, "brotli_bytes": 4100000 }
  ]
}
```

The entries are named as in the `--json` report, so today's sizes make a first budget:

```bash
rune-web-build build -p mek-app --out target/web --json |
  jq '{files: [.files[] | {path, raw_bytes, gzip_bytes, brotli_bytes}]}' > web-budget.json
```

- A file larger than a limit is exit 16. The message names every such file with its size, the limit and the bytes over it. As
  after any failed build there is no bundle; build without `--budget` to look at one.
- A file at its limit passes. A file of the bundle that the budget doesn't name also passes, and the report says it has no limit.
- The budget is read before cargo starts. One that can't be read, has a key the tool doesn't know, lacks one of the three limits, names
  a file twice or names none is exit 17. So is one that names a file the bundle doesn't have (only the `.wasm`, `.js`, `.json` and `.ttf`
  files have sizes in the report), unless another file is over its limit: then it is exit 16 and the message has both.

### Reuse

A build leaves a record in its bundle, `.rune-web-build.key`: the SHA-256 of each thing it read. The next build to the same
`--out` compares. If all of it is the same, and each file of the bundle is as it was written, cargo and the other steps don't run, the
exit code is 0, and the report says `reused the earlier bundle` (`"reused": true` with `--json`; there are no steps then, and no
times per file). Otherwise it builds, and the report names what changed. To build anyway, delete the bundle.

What is in the key:

- Every file in the folder of the package and of each package at a path that it is built from with these `--features`, also behind a
  link to a folder, and `Cargo.lock`, which pins the packages that cargo fetched into its home. It doesn't pin files edited in a folder
  of vendored packages (`cargo vendor`). Not in the key are `.git`, folders with a `CACHEDIR.TAG` (cargo's target folders have one), bundles of this tool, and other packages inside a package's folder. A dependency
  for another system (`[target.'cfg(windows)'.dependencies]`) counts as one that is built.
- The `Cargo.toml` of every package that `cargo metadata` lists outside of cargo's `registry` and `git` folders (so at a path or
  vendored), and those it can inherit from: also of packages that only tests need, that other members of the workspace use, or that are outside the workspace. With resolver 1, the features they ask for
  can be on in your build. Of a package that yours doesn't use, or only in tests, the other files can change without a new build.
- If the build script of a package at a path prints neither `rerun-if-changed` nor `rerun-if-env-changed`, cargo looks at the package's
  whole folder. Then the folders with a `CACHEDIR.TAG` and the bundles in there are in the key too, also if git ignores them, but for
  this build's own. So a second target folder in such a package is hashed, and each change in it is a new build. So is what a link in
  there leads to in cargo's target folder. If the package's manifest has an `include`, a `.git` in the package counts too.
- Files outside of these folders that the package includes, and the files, folders and variables that build scripts ask cargo to watch,
  also those of `env!` and `option_env!`. They are read from the notes rustc and cargo leave for each crate. If the path goes through a
  link, where it leads is in the key too. Of a folder that a build script watches, everything in it counts, empty folders too, but for
  the bundle that is being built.
- Cargo's config files, the toolchain files, and the files and programs these name, such as a wrapper or a linker.
- The versions of cargo and rustc, and the bytes and version of `wasm-bindgen`, `wasm-opt`, `rune` and this tool.
- The folder the tool is run from: with resolver 1, cargo gives `--features` and `--no-default-features` to the package of that folder,
  not to the one in `-p`. So the same command from another folder builds.
- The flags, but for `--out`, `--budget` and `--json`. The budget of this run is checked against the bundle, reused or not.
- Variables that start with `CARGO`, `__CARGO`, `RUSTC`, `RUSTFLAGS`, `RUSTUP_TOOLCHAIN`, `WASM_BINDGEN_`, `BINARYEN_`, `RUNE_` or
  `SOURCE_DATE_EPOCH`, but for cargo's on output, downloads, registries (their tokens) and the number of jobs.
- `/etc/os-release` and the version of `cc`, for the system that links build scripts and macros.

Good to know:

- The key has the paths of the workspace, cargo's home and the target folder, since they can end up in the module. A bundle copied to
  another path is built again.
- `cargo metadata` needs the crates for every system, also those only Windows needs, and downloads what is missing. Offline without
  them, no build is reused, and the report says so: run `cargo fetch --locked` without `--target` before.
- It sees what cargo sees. A build script or macro that reads something outside its package and doesn't tell cargo (the time, the network,
  the output of `git`) is not seen, as it isn't by `cargo build`.
- If a source is replaced by a file with an older modification time, or edited in a vendored package, cargo keeps its old build, and the
  bundle made of that is recorded under the new key. So after `touch` or `cargo clean` delete the bundle too.
- A build is never reused, and the report says why, if something in the key changed while it ran (also if it was changed back: the
  time of the last write of each file and link tells), if a build script watches a file that
  isn't there or a folder with cargo's target folder in it (cargo runs it every time), if cargo left no notes, or if the toolchain was
  built from source. So name what the script reads, `rerun-if-changed=assets`, not `.` in a package that has the target folder in it. If the
  script names nothing, a package's own `target` does no harm: cargo passes over it. A target
  folder with another name in there does, and one that is a link.
- It asks git only where cargo does and it matters: the build script names nothing, and the package has cargo's `target` or another
  package in its folder. If git tracks files in that `target`, or can't answer, the build is not reused. A folder whose `Cargo.toml` git
  doesn't list is not another package for cargo, so what is in it is in the key.
- A linker script that `RUSTFLAGS` names by a path from the workspace's folder is not in the key if the tool is run from another one. Cargo
  doesn't build again for a change in it either.
- The record has paths and names of variables, and hashes, never values. Keep files that start with a dot off a public web server.
- `tests/reuse.rs` changes each input of a recorded key and expects a new one, and holds the key against every file a real
  build opens, listed by `strace`. That build has no `--split`, so what the real `rune` opens has not been listed.

### What it touches beside `--out`

| Path | What the tool does with it | Its own if |
| --- | --- | --- |
| `<out>` | removes and replaces it | it is a folder, not a link, and is empty or has a `.rune-web-build` file this tool wrote |
| `<out>.partial` | works in it, then renames or removes it | it is a folder, not a link, and is empty or has a `.rune-web-build.building` file this tool wrote |
| missing parent folders of `<out>` | makes them | |

- No other path beside `<out>` is created, opened or removed. (Cargo writes to its own target folder.) A
  `<out>.lock` from an earlier version of this tool is no longer used, and is left for you to delete. So is a
  `<out>.partial` that such a version left when it was killed: it has no `.building` file, so it is exit 14 until you move it.
- Anything else at either path when the build starts is kept as it is, whatever it is: exit 14, or 13 if the tool can't read
  it. Nothing has been changed then, so **an earlier bundle in `<out>` is still there** and is not from this build; when
  `<out>.partial` is the problem, the message says so.
- Before it removes an earlier bundle, the build tries in each of its folders whether files can be removed there (it makes and
  removes a `.rune-web-build.probe` file). If one is read-only, that is exit 13, the message names the folder, and the earlier bundle is
  still there, whole. What that doesn't find, such as a single file the system protects, is exit 13 with part of the bundle gone;
  its `.rune-web-build` file goes last, so the next build still knows it as its own. A folder where files can be made but not
  removed (an append-only one) keeps the probe file, and the message says so.
- While one build has `<out>.partial`, a second one to the same `--out` stops with exit 15 and changes nothing. The lock is on
  the `.building` file inside that folder, so it holds however the path is written, also through a linked parent folder. It
  holds only as long as that file is there: if somebody removes or moves the folder, another build can start. The first
  one then stops, as the next point says, and doesn't publish or remove the other's folder.
- Before each write, rename and delete of its own, the build looks whether `<out>.partial` is still a real folder with the
  very `.building` file it has locked. If not, it stops with exit 14 and leaves what is there now; the earlier bundle is
  gone by then. If cargo failed anyway, its exit code is kept and the message says both.
- The look and what follows it are two steps, so a swap in the short time between them is not always caught. Deleting never
  follows a link put at the folder's path. But a folder swapped in right before the last rename is published (the build looks again and
  then fails with exit 14), and `wasm-bindgen` or `wasm-opt` can write into a folder that is swapped in while it
  runs (the build stops after it). If that folder is a second build's, started after `<out>.partial` was removed, the second build
  can't tell the first one's files from its own: it can publish them, with exit 0. Don't move or remove `<out>.partial` while a build runs.
- A killed build doesn't block the next one, which clears what it left. If the `wasm-bindgen` or `wasm-opt` it had started is
  still running, the folder stays locked until that ends.
- `--out` can be on a network file system that has file locks. Tried on Linux, each with client and server on one machine
  (2026-12-25): sshfs 3.7.3, and in a VM with Linux 6.8 NFS 3, NFS 4.2 and SMB 3.1.1 (Samba 4.19). Two machines that share a
  folder are kept apart only if its locks reach both. On NFS, `<out>.partial` can't be removed while a build runs. SMB renames
  no folder with an open file in it, so there the build lets go of its lock for the last rename, tries it for up to 2 seconds (Linux closes a file there up to a
  second late), and looks afterwards whether another build took the folder (exit 14).
- `--out` can't end in `.partial` (exit 2).

## Boot check

```bash
rune-web-build boot target/web --json
```

It serves the folder on this machine only, loads it in a headless Chromium, and passes when the app has drawn a first frame. The
report has the time of the whole check, of the browser's start, and from loading the page to the first frame.

- **The page** is the bundle's `index.html`. Without one it is an empty page of the tool's that starts the one `NAME.js` with a
  `NAME_bg.wasm` there is, as `build` writes them. An app that needs more of its page, such as a canvas with an id or a loader, needs an `index.html`.
- **The paths**: first WebGL2, in a browser that has no `navigator.gpu`. Then WebGPU, if the browser finds an adapter on this
  machine; if not, the report says it did not run. The report also says when the app drew with WebGL2 there. `--gpu webgl2` or
  `--gpu webgpu` tries only that one, which a bundle built for one of them needs. With `--gpu webgpu`, no adapter is exit 27 and a
  frame drawn with WebGL2 is exit 26. WebGL2 is always drawn in software, and so is WebGPU on Linux.
- **A first frame** is a draw or blit to a canvas in the page. Clearing alone, drawing to a framebuffer of the app's own, or to a
  canvas that is not in the page is none, and neither is a draw the browser refuses (a shader that doesn't compile), a 2D canvas or
  one drawn from a worker. What the frame looks like is not judged.
- **It fails** with exit 25 on a panic message in the console, on an error or rejected promise nothing caught, and when the page
  crashes; with exit 26 when there is no frame within `--timeout` seconds (30 by default, for each path). The message has the
  console's errors and the files that were asked for and are not in the bundle.
- **The network** is cut off: the page reaches only this machine, `127.0.0.1`.
- **The browser** is `chrome-headless-shell` on `PATH`, at exactly the version in `src/tools.rs`. The tool never downloads it: a
  missing or other version is an error with the archive's address and SHA-256. The tool checks the version, not the SHA-256: that is
  for whoever downloads it, as `ci.yml` does. It runs without Chromium's sandbox, which root and many containers don't allow, so
  boot only what you would also run.

## Exit codes

| Code | Means |
| --- | --- |
| 0 | Built, or the earlier bundle is still the answer; the report on stdout says which |
| 2 | No command given (nothing was done), or a usage error (a bad `--name`, `--out` or `-p` included) |
| 3 | No `Cargo.toml` here or above, or `Cargo.lock` can't be read |
| 4 | `Cargo.lock` has no `wasm-bindgen`, or more than one version of it |
| 5 | `wasm-bindgen` is not on `PATH` |
| 6 | `wasm-bindgen` on `PATH` is not the lockfile's version |
| 7 | cargo could not be run, or was killed before it had an exit code |
| 8 | cargo succeeded and reported no wasm file for the package (or target) asked for, or one that is not there, or several |
| 9 | `wasm-bindgen` failed, wrote no module, or the module is not among the compressed files |
| 10 | `--opt` asked for and `wasm-opt` is not on `PATH` |
| 11 | `wasm-opt` is not the accepted release |
| 12 | `wasm-opt` failed |
| 13 | Reading, writing or serving the bundle failed, an earlier one can't be removed, there was nothing to compress, or a compression thread panicked |
| 14 | `--out` or `<out>.partial` is something this tool didn't write: nothing was changed. Or one of them was moved, removed or replaced during the build: there is no bundle of this build, and what is there now was left |
| 15 | Another build, or a program it started, is writing to the same `--out`; nothing was changed |
| 16 | A file of the bundle is larger than its limit in `--budget`; the message names the file, the limit and the growth |
| 17 | The `--budget` file can't be read or is not a valid budget, or it names a file the bundle doesn't have |
| 18 | `--split` asked for and `rune` is not on `PATH` |
| 19 | `rune` is not of the revision in `Cargo.lock`, or `Cargo.lock` has no Rune, several, or one without a revision |
| 20 | `rune split` failed, or wrote files or a manifest that can't be used |
| 21 | `chrome-headless-shell` is not on `PATH` |
| 22 | `chrome-headless-shell` is not the accepted version |
| 23 | The browser could not be started, ended early or did not answer |
| 24 | `boot` was given no bundle, or one without an `index.html` that has no app or several |
| 25 | The app panicked, threw an error nothing caught, or its page crashed |
| 26 | No first frame within the time limit, or with `--gpu webgpu` one that WebGPU didn't draw |
| 27 | `--gpu webgpu` and the browser finds no WebGPU adapter |
| other | cargo's own exit code when `cargo build` fails (101 for a compile error), kept as it is |

## Measured

### One module

Machine: a 4-vCPU, 3.9 GB x86_64 cloud VM, rustc 1.100.1, `wasm-bindgen` 0.2.129, 2026-12-20. mek's app at the head of
tinkworks/mek#501 (`9a65fa8`), Rune at `85ff08c`, cold target directories, dependencies fetched beforehand. Both
builds use the size preset of Rune's `scripts/web-build.sh` (`--size`: opt-level z, fat LTO, 1 codegen unit,
panic abort, no debug info), for the one WebGPU variant, without `--split`.

| | mek's `web-build.sh mek-app --size` | `rune-web-build build -p mek-app` |
| --- | --- | --- |
| cargo, cold | 242 s | about 244 s (292 s in all, less the two rows below) |
| `wasm-bindgen` | inside the script | 4.4 s |
| `app_bg.wasm`, raw | 14,014,879 B | 14,016,455 B (+0.011%: the module's name is in its glue) |
| gzip 9 and Brotli 11 of the bundle's 20 files | `finish.py`'s `compress()`: 53.9 s | 42.8 s |
| `app_bg.wasm` gzip / Brotli | 5,434,098 / 4,015,117 B | 5,438,107 / 4,017,931 B (+0.07%) |

The commands are in the pull request. The numbers are one run each on a shared VM, so each time is rough.

### Split

Machine: a 4-vCPU, 15 GB x86_64 cloud VM (Xeon, 2.10 GHz), rustc 1.100.1, `wasm-bindgen` 0.2.129, node 22, no `wasm-opt` or
`esbuild`, 2026-12-25. mek's app at tinkworks/mek `80cf35d`, Rune and its `rune` at `85ff08c`. Each side had its own cold target
directory for its first variant, and dependencies fetched beforehand. In mek's `app` folder:

```bash
# Rune's script, as mek's ci/Dockerfile calls it: both variants in one run
RUNE_CLI=rune web-build.sh mek-app --split --dual-gpu --webgl-lto fat --out ref

# This tool, with the script's size preset and path flags
export CARGO_PROFILE_RELEASE_OPT_LEVEL=z CARGO_PROFILE_RELEASE_LTO=fat CARGO_PROFILE_RELEASE_CODEGEN_UNITS=1 \
  CARGO_PROFILE_RELEASE_PANIC=abort CARGO_PROFILE_RELEASE_DEBUG=0 CARGO_PROFILE_RELEASE_STRIP=debuginfo \
  RUSTFLAGS="--remap-path-prefix=$HOME=/home --remap-path-prefix=$HOME/.cargo=/cargo"
rune-web-build build -p mek-app --name app --split --out gpu
rune-web-build build -p mek-app --name app-webgl --split --chunk-tag webgl --features rune/webgl --out webgl
```

| | `web-build.sh`, then `finish.py`'s `compress()` | `rune-web-build build --split` |
| --- | --- | --- |
| both variants, in all | 396 s + 36.6 s | 237.9 s + 125.3 s = 363.2 s |
| cargo, WebGPU then WebGL | inside the script | 172.1 s, 62.6 s |
| `rune split` | inside the script | 30.2 s, 31.3 s |
| gzip and Brotli | sizes inside the script, copies in the 36.6 s | 32.8 s, 28.6 s |
| `main` and its 23 chunks, each variant | | the same bytes and names |
| manifest, each variant | | the same values, `build_id` and SHA-256s included, but for `brotli_bytes` |
| `brotli_bytes`, summed | 4,155,921 / 4,158,795 B (node's encoder) | 4,161,186 / 4,162,458 B (+0.13% / +0.09%) |

The sizes differ because the encoders do: this tool writes those of its own `.br` files. The script's time also has work this
tool doesn't do (the loaders, the page, the `spell` module), so the two totals are not of the same work. One run each.

## License

[FSL-1.1-ALv2](LICENSE-FSL.md)
