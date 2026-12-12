# OA Benchmarks (Verified Real-World Runs)

Every row below comes from balanced interleaved A/B runs (`oa compare --check-output` or `oa verify`) on real upstream repositories. Each entry lists exact wall-time medians, 95% bootstrap confidence intervals, Mann-Whitney U p-values, Peak RSS changes, and SHA-256 output verification.

## Upstream pull requests

| Repository | Language | Workload | Wall (median) | Speedup (95% CI) | Peak RSS | Equivalence & Tests | Link |
| --- | --- | --- | --- | --- | --- | --- | --- |
| `gabime/spdlog` | C++11/20 (`-O3`) | Coalesced per-second time runs in `pattern_formatter` + 2-digit LUT in `fmt_helper.h` across 1.8M log messages (merged) | 102.57 -> 66.41 ms | **1.55x** `[1.54x, 1.56x]`, `p = 0.0000` | unchanged | `ctest`, GCC, Clang, and C++20 `std::format`, identical SHA-256 | [PR #3718](https://github.com/gabime/spdlog/pull/3718) |
| `dandavison/delta` | Rust | Reusable `AlignWorkspace`, hunk-level pre-tokenization + unmatched-width pruning, lockstep style sweep, reusable `syntect` highlighters on 14,514-line diff corpus (merged) | 342.07 -> 184.37 ms | **1.86x** `[1.84x, 1.86x]`, `p = 0.0000` | unchanged | 573 unit/integration/TUI tests + clippy clean, identical SHA-256 | [PR #2368](https://github.com/dandavison/delta/pull/2368) |
| `psf/black` | Python | Precompiled `blib2to3` parser DFA tables and hot-path allocation cuts across 4 Black modules (merged) | 1832.84 -> 1476.61 ms (`black.format_str`), 455.09 -> 381.65 ms (`lib2to3_parse`) | **1.23x** `[1.16x, 1.27x]` (`format_str`), **1.19x** `[1.18x, 1.27x]` (`parse`), `p = 0.0000` | **-5.1%** (`format_str`), **-8.6%** (`parse`) | 575 pytest tests + 31 subtests, identical SHA-256 | [PR #5754](https://github.com/psf/black/pull/5754) |
| `jqlang/jq` | C (`-O2`) | Array subtraction (`-`) on numbers, strings, objects | 535.6 -> 4.3 ms (numbers) | **124.36x** (numbers), **69.76x** (strings), **25.29x** (objects), `p = 0.0000` | -0.8% | 9/9 test suites, ASan/LSan/UBSan clean, identical SHA-256 | [PR #3768](https://github.com/jqlang/jq/pull/3768) |
| `boykopovar/AnyPS5` | C++20 | Relinker `Amd64OnlyInstructionMatcher` stream rewrite | 617.3 -> 122.6 ms | **3.26x to 5.03x**, `p = 0.0000` | 164.9 -> 54.4 MiB (**-67.0% to -67.5%**) | 36/36 CTests + conventions, identical byte output | [PR #28125](https://github.com/boykopovar/AnyPS5/pull/28125) |
| `boykopovar/AnyPS5` | C++20 | `X64InstructionDecoder` over 3.9 MiB `.text` (~9M insns, merged) | 109.66 -> 63.87 ms (`DecodeInstruction`), 80.12 -> 56.03 ms (`Decode`) | **1.70x** `[1.68x, 1.72x]` / **1.43x** `[1.42x, 1.45x]`, `p = 0.0000` | -0.3% to +1.3% | 8/8 CTests, 472,032-vector differential oracle (0 mismatches), identical SHA-256 | [PR #28223](https://github.com/boykopovar/AnyPS5/pull/28223) |
| `sharkdp/bat` | Rust (LTO) | `--list-languages`, single small file (`--color=always` / `--style=plain`), multi-file startup (merged on `master`, scoped without stdout buffering per review) | 4.65 -> 2.86 ms (`--list-languages`), 4.99 -> 3.51 ms (small file) | **1.62x** `--list-languages`, **1.43x** small file, **1.11x** plain, **1.08x** multi-file, `p < 0.0001` | Peak-live heap **-36.8%** (`-60.1%` churn) `--list-languages`, **-36.7%** small file, **-31.6%** multi-file | Full cargo test suite, identical SHA-256 across all 4 workloads | [PR #4165](https://github.com/sharkdp/bat/pull/4165) |
| `sharkdp/bat` | Rust (LTO) | Zero-copy `Cow<'_, str>` preprocessor and ASCII printer fast path (merged for `v0.26.0`) | 49.42 -> 26.88 ms (wrapped) | **1.80x** wrapped, **1.32x** `--show-all`, `p = 0.0000` | unchanged | Full upstream test suite, identical SHA-256 | [PR #4154](https://github.com/sharkdp/bat/pull/4154) |
| `Delgan/loguru` | Python | Per-record allocation cuts across `aware_now`, `_log`, and ISO/HMS formatters (merged) | 4 commits, 1.04x to 1.16x each | **1.04x to 1.16x** per commit | -2.9% | 22/22 CI checks, 4/5 safe commits merged | [PR #1557](https://github.com/Delgan/loguru/pull/1557) |
| `bootandy/dust` | Rust | Walking `/usr/share` (205,521 files, 8,532 dirs) across 6 modes | 42.46 -> 27.51 ms (default), 48.84 -> 23.30 ms (`-D`), 204.33 -> 87.42 ms (`-t`) | **1.56x** (default), **2.10x** (`-D`), **2.33x** (`-t`), `p = 0.0000` | 67.2 -> 29.1 MiB (**-56.6%** default), 60.2 -> 16.5 MiB (**-72.6%** `-D`) | 90/90 cargo tests, identical SHA-256 across 16 CLI flag combinations | [PR #664](https://github.com/bootandy/dust/pull/664) |
| `Python-Markdown/markdown` | Python | Pure `convert()` + CLI on large Markdown docs | 497.3 -> 258.8 ms (`convert`), 138.4 -> 90.3 ms (CLI) | **1.92x** (`convert`), **1.53x** (CLI) | unchanged | 1,230/1,230 unittest pass, identical HTML SHA-256 | [Showcase](docs/showcases/python-markdown.md) |

## Local reproducible showcases

Full session ledgers, profile diffs, rejected dead ends, and apply-ready `.patch` files live under [`docs/showcases/`](docs/showcases/):

| Repository | Language | Workload | Wall (median) | Speedup | Peak RSS | Notes | Ledger & Patch |
| --- | --- | --- | --- | --- | --- | --- | --- |
| `Textualize/rich` | Python | Table render + CLI | 1047.8 -> 283.6 ms | **3.69x** (Table), **2.49x** (CLI), `p = 0.0000` | **-20.3%** | 954/954 pytest pass, exact ANSI SHA-256 | [rich.md](docs/showcases/rich.md) |
| `Keats/tera` | Rust | Template suite + HTML escape | 130.5 -> 43.9 ms | **2.98x** suite (5.27x table, 3.54x escape), `p = 0.0000` | -72.4% insns | 99/99 cargo tests, caught 1 regression (`0.92x`) | [tera.md](docs/showcases/tera.md) |
| `DaveGamble/cJSON` | C (`-O3`) | Parse + print loop | 104.2 -> 55.6 ms | **1.89x**, `p = 0.0000` | -39.7% insns, -55.7% br-miss | 19/19 CTest pass (`-Werror`), 180 locked files | [cjson.md](docs/showcases/cjson.md) |
| `nodeca/js-yaml` | TypeScript / Node | `yaml.load` 6.9 MB + CLI | 78.3 -> 44.2 ms | **1.77x** (`load`), **1.37x** (CLI) | **-32.8%** (-58.5 MiB) | 1,633 tests pass, rejected 1 noise edit (`p = 0.0404`) | [js-yaml.md](docs/showcases/js-yaml.md) |
| `brave/adblock-rust` | Rust | 134k filter rule matching | 142.7 -> 136.1 ms | **1.05x**, `p = 0.0002` | 3.05 IPC | 246/246 cargo tests, blocked 2 regressions + 2 noise | [adblock-rust.md](docs/showcases/adblock-rust.md) |
| `examples/ram_aggregator` | Python | Bundled `--metric rss` walkthrough | 1.29x faster | **8.34x less Peak RSS**, `p = 0.0002` | 160.0 -> 19.2 MiB (**-88.0%**) | Exact SHA-256 (`6f5b1b2e`) | [ram-aggregator.md](docs/showcases/ram-aggregator.md) |

## Reproducing any comparison locally

Compare any two binaries or git revisions with interleaved A/B pairs, stdout SHA-256 equivalence, Peak RSS, live Linux peak-heap diff (`--heap-track`), and diverging SVG charts:

```bash
# Compare a branch against main with live peak-live heap diff and SVG charts
oa compare --git main \
  --build "cargo build --release" \
  --bench "./target/release/my_cli input.dat" \
  --pairs 15 --check-output --heap-track \
  --markdown --svg pareto.svg --diff-svg heap-diff.svg
```
