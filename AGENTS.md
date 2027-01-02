# rune-web-build

Builds a Rune app for the browser, checks its size against a budget, and checks that it starts.

## Rules

- Work on a branch and open a pull request. Never push to `main`.
- A check answers in under a second. Work grows with the change or the named target, never with the
  size of the repository.
- Never report success for work that didn't happen: no match, no input or an unreadable file is an
  error with its own exit code.
- A new dependency needs a reason: `default-features = false`, only the features used, one version
  of every crate (`deny.toml`).
- No `unsafe`.
- Unit tests live in the module. `tests/cli.rs` runs the built binary. Tests write only under
  `CARGO_TARGET_TMPDIR`.
- A number in the README names the machine, the date and the command that reproduces it.

## Validate

```bash
cargo fmt --check && cargo lint && cargo t
```

CI also runs `cargo deny`, repo-rules (`repo-rules.toml`), lock-rules, `cargo shear`, actionlint, zizmor,
shellcheck and typos, and on pull requests nagz, which is advisory: it warns and never fails the job. On the
`release-bump` pull request, release-plan decides whether the build can be skipped. `ci` is the one check to require.
`ci/tools.txt` and `ci/tools.sha256` pin repo-rules, lock-rules, nagz and release-plan, released binaries that
`scripts/pinned-binary.sh` downloads and checks; they are copied from the template, so a bump
is made there and copied out, never here.

## Main is red

The run summary lists the merges it covers. Run the failed test alone at a commit in that range
until you find the one that broke it, then fix forward:

```bash
gh workflow run ci.yml -f job=rust -f ref=<full sha> -f test='test(=name)'
```

## Map

- `src/main.rs`: the command line and the order of the steps. It must never exit with 0 without having done something.
- `src/build.rs`: cargo, `wasm-bindgen` and `wasm-opt` as child processes. `src/tools.rs`: the versions it accepts.
  `src/lockfile.rs`: the `wasm-bindgen` version in `Cargo.lock`. `src/failure.rs`: the exit codes (the README's table).
- `src/bundle.rs`: the output folder, written to `<out>.partial` and renamed, under a lock on a file in that folder; its header is the rule for
  which paths the tool may touch, and what it can't rule out when somebody swaps a folder during a build. `src/compress.rs`: gzip and Brotli, in parallel.
  `src/budget.rs`: the size budget. `src/report.rs`: the text and JSON report.
- `src/split.rs`: `--split`, Rune's `rune split` around `wasm-bindgen`, and the manifest, written after the copies whose sizes it has.
  `src/snippets.rs`: the names of `wasm-bindgen`'s snippet folders in a split build.
  `tests/cli.rs` has only a fake `rune`; that the real one gives `web-build.sh`'s chunks was compared by hand (README, "Measured").
- `src/key.rs`: what a build reads, as names and SHA-256s, known before cargo runs. `src/track.rs`: the rest, from the notes cargo and
  rustc leave. `src/reuse.rs`: the record in the bundle, and whether the earlier bundle is the answer. Whatever can't be told is
  a build that is not reused. A new flag has to be put in or out of the key in `ask` (`src/main.rs`), or it doesn't compile.
- `tests/reuse.rs`: changes every input of a key, and audits a real build of `tests/fixtures/reach` with `strace` (Linux). A new kind of
  input fails there until `change` has a case for it.
- `tests/fixtures/hello`: the crate `tests/cli.rs` really builds for wasm; CI installs `wasm-bindgen` (its version is in the
  fixture's lockfile and `ci.yml`), `strace` and `wasm-opt` (release and SHA-256 in `ci.yml`) for it; `node`, which the runner has, judges whether the optimized
  module is valid. Without them three tests fail. Its feature `panics` makes it panic at start.
- `src/boot.rs`: the boot check, and what counts as a failed start. `src/frame.js`: runs in the page and tells the first frame.
  `src/browser.rs`: the browser's process and pipe. `src/serve.rs`: the bundle over HTTP. The browser's version and SHA-256 are in
  `src/tools.rs` and `ci.yml` (repo-rules compares them); without it on `PATH` the boot tests fail.
- `tests/cli.rs`: runs the built binary.
- `mek/pull-request.js`: what [mek](https://github.com/tinkworks/mek) checks on a pull request, beside `ci.yml`.

## Next

From tinkworks/mek#463, in this order:

1. Done: `build` compiles for `wasm32-unknown-unknown` and runs the `wasm-bindgen` version in the lockfile.
2. Done: optional `wasm-opt` (release 126), then gzip and brotli side by side, each step's time in the report.
3. Done: `--budget`, a checked-in file with raw and compressed bytes. Over it fails and names the growth.
4. Done: `boot`: a pinned headless browser, and a failure on a panic or no first frame within a time limit.
5. Done: a key over everything the build reads, so an unchanged build answers from the earlier bundle. A property test changes
   each input and expects a new key; a recorded build lists the files that were really opened. Left: that list for `--split`, which
   needs the real `rune`.
6. Measured once for steps 1 and 2, and for `--split` (README, "Measured"). Still from Rune's script: the loaders, the page and
   the side assets (#11). Then `webBuild()` and `webBoot()` in mek, then releases.
