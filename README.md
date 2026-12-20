# rune-web-build

Builds a Rune app for the browser, checks its size against a budget, and checks that it starts.

**Status:** nothing works yet. The command exits with 2 and says so. The plan is in [AGENTS.md](AGENTS.md).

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

## Build

```bash
cargo build --release
```

## Exit codes

| Code | Means |
| --- | --- |
| 2 | No answer. Today, always, except for `--help` and `--version` |

## License

[FSL-1.1-ALv2](LICENSE-FSL.md)
