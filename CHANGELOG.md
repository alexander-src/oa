# Changelog

All notable changes to `oa` are documented in this file.

## [0.12.0] - 2026-11-30

### Multi-candidate matrix comparison and statistical git bisection
- Added multi-candidate cyclic round-robin matrix comparison (`oa compare <BASE> <CAND_1> <CAND_2> ...` and `oa compare --git-refs <R1,R2,...> --bench <CMD>`) rotating execution order every round (`[0,1,2]`, `[1,2,0]`, `[2,0,1]`) with baseline-referenced Mann-Whitney U p-values, 95% bootstrap CIs, Peak RSS deltas, SHA-256 output equivalence checks, fastest-to-slowest ranking, and RAII detached shadow worktree cleanup (#26).
- Added statistical git regression bisection (`oa bisect --good <REF> --bad <REF> --bench <CMD>`) searching first-parent commit history in `O(log N)` steps over two reusable RAII detached shadow worktrees with interleaved good-vs-commit benchmarking, `--threshold`, `--max-rss-regression`, `--check-output`, `--markdown <FILE>`, and `--html <FILE>` exports (#27).

### Self-contained HTML, RFC 4180 CSV, SARIF 2.1.0, and Unix manpage exports
- Added a zero-dependency dark/light HTML report renderer (`oa report --format html`, `oa compare --html <FILE>`, and `oa bisect --html <FILE>`) with inline CSS, embedded inline SVG charts (including matrix and bisect bar charts), strict HTML escaping, and non-finite float guards (#26, #27).
- Added RFC 4180 CSV (`oa report --format csv`) and SARIF 2.1.0 (`oa report --format sarif`, `oa compare --sarif <FILE>`) exporters mapping `OA001` (wall regression), `OA002` (peak RSS regression), `OA003` (equivalence mismatch), and `OA004` (Cheat Guard lock violation) for GitHub Code Scanning (#27).
- Added built-in Unix `man(1)` roff generation (`oa man [-o|--out <FILE>]`) verified with `groff -Tutf8 -man -ww -z` (zero warnings), updated Bash/Zsh/Fish completions across all subcommands and formats, and bundled `oa.1` at archive root across all Linux (GNU + musl), macOS, and Windows release archives (#28, #29).

### Discovery, Cheat Guard hardening, and deterministic fuzzing
- Switched `discover::find_files_matching` and `benchgen::detect_go_benchmarks` to `fs::symlink_metadata` so directory symlink cycles cannot loop or OOM, capped Go benchmark scanning at depth 8, removed duplicate `PATH` lookup in `discover.rs`, fixed venv Python path resolution via `Path::with_file_name`, and expanded Cheat Guard auto-lock coverage for root C/C++ test files (`*_test.{c,cc,cpp,cxx}`) and suffix benchmarks (`*_bench.rs`, `*_bench.py`, `*.bench.{js,ts,mjs}`, `*_benchmark.*`) (#25).
- Added a zero-dependency Xorshift64 deterministic invariant and fuzz stress suite (`tests/fuzz_invariants.rs`) exercising 8,500+ randomized cases across statistics, profiler/heaptrack parsers, HTML/SVG/CSV/SARIF escaping, MCP JSON-RPC framing, and bisection binary search (#28).

## v0.11.0

### CLI, completions, and GitHub Action
- Added `--flag=value` parsing across all 19 subcommands (`init`, `profile`, `evaluate`/`bench`, `checkpoint`, `ledger`, `report`, `diff`, `clean`, `discover`, `benchgen`, `run`, `verify`, `status`, `compare`, `demo`, `doctor`, `setup`, `completions`, `mcp`), with explicit errors when a boolean flag receives `=value` (for example, `--json=true`).
- Removed the naive `-h`/`--help` argument pre-scan so option values such as `--ignore-line --help` and `--hypothesis -h` are no longer hijacked as help requests; added `--` passthrough to `oa compare` and fixed `oa help <subcommand>` to print command-specific help.
- Added `oa completions <bash|zsh|fish> [--out <FILE>]` generating self-contained shell completion scripts covering all subcommands, flags, and enum values.
- Expanded `action.yml` with `max-rss-regression`, `max-wall-regression`, `copy-files`, `env`, `label-a`, and `label-b` inputs, added structured outputs (`wall-change-pct`, `rss-change-pct`, `peak-rss-a-kb`, `peak-rss-b-kb`, `outputs-identical`), added a Peak RSS row to step summaries when RSS metrics are captured, and guarded JSON parsing cleanly on command failure.

### MCP server and diagnostics
- Exposed `oa_doctor` and `oa_clean` (requiring `confirm: true` with optional `delete_refs`) in `oa mcp`, bringing the MCP server to 14 tools and syncing `oa mcp --help`.
- Fixed multi-header HTTP/LSP `Content-Length` framing in `oa mcp` (case-insensitive headers, `Content-Type` before `Content-Length`, 16 MiB cap before allocation), added `-32700` parse-error recovery without closing stdio, and enforced strict `format` validation on `oa report` and `oa diff`.
- Added `rust:cargo` (all platforms) and `linux:pahole` (Linux) diagnostics to `oa doctor`.
- Fixed `oa setup` and `oa doctor` parity across all five supported agents (`claude`, `antigravity`, `cursor`, `gemini`, `codex`): install `SKILL.md` for every target, validate unknown `--agent` values, ignore commented TOML headers in Codex configs, and match Claude Code detection paths.

### Profilers, runner, git, and statistics
- Added quote-aware shell operator detection and switched Node, Go, Python, and local ELF binary detectors to `split_shell_words`, fixing quoted paths with spaces, quoted Go `-run 'TestA|TestB'` regexes, and leading Node runtime flags (`--max-old-space-size=...`, `--experimental-*`, `--expose-gc`, `-r`/`--require`).
- Updated Linux `perf stat` CSV parsing to strip hybrid Intel PMU prefixes (`cpu_core/`, `cpu_atom/`, `cpu/`) and modifiers (`:u`, `:k`, `:uh`, `/u`), sum counts across hybrid clusters, and skip `<not counted>` and `<not supported>` rows cleanly.
- Fixed two-token Go `-cpuprofile <path>` and `-memprofile <path>` stripping in `profile_go`, normalized Windows project paths in the Python profiler harness with `os.path.normcase`, implemented the macOS `/usr/bin/sample` `Call graph:` fallback when `Sort by top of stack` is empty or absent, and appended a diagnostic note to `report.diagnosis` when `--heap-track` does not apply.
- Replaced shell-forking `command_exists` with a pure-Rust `PATH`/`PATHEXT`/permission lookup, added cached GNU `/usr/bin/time` probing (`has_gnu_time`) so BusyBox/Alpine falls back cleanly to Python rusage, stripped trailing macOS BSD `time -l` blocks from `RunOutcome.stderr`, added Linux ARM64 `/proc/cpuinfo` (`Model`/`Hardware`) and Windows `PROCESSOR_IDENTIFIER` CPU model fallbacks, and aggregated Windows child CPU times via `JobObjectBasicAccountingInformation`.
- Passed `-c core.quotepath=false` in git commands so non-ASCII filenames are never octal-escaped, and hardened `restore_working_tree_to_ref` to unstage and delete tracked or staged files absent from `target_ref` and prune newly emptied parent directories while leaving `.oa/` untouched.
- Fixed missing `--output-file` handling in the equivalence guard (reported deterministically as `EquivalenceFail`, clearing stale output files before candidate runs), replaced unchecked hash prefix slicing with UTF-8 safe helpers, checked `exit_code != 0` inside timed benchmark loops in `init_session` and `evaluate_session`, and rejected non-finite or non-positive `alpha`, `min_speedup`, and guardrail ratios upfront.
- Escaped single quotes in `oa run` agent prompt commands on Unix and Windows, and short-circuited `oa run` with `AGENT_FAILED` when an agent exits non-zero without editing the working tree.
- Wired Meson (`meson.build`) discovery, fixed inline `#` comment stripping in `Cargo.toml`, stopped `Makefile` variable assignments (`:=`, `?=`, `+=`) from matching targets, and discovered root-level Python test files (`test_*.py`, `*_test.py`).
- Hardened `bootstrap_speedup_ci` against degenerate/zero/non-finite inputs with scratch buffer reuse, escaped pipes/newlines/backticks in Markdown reports, styled SVG regressions distinctly from speedups with finite float guards and XML escaping, and added FIPS 180-4 SHA-256 test vectors.

### Build, CI, and release packaging
- Added CI `msrv` verification on Rust `1.75.0`, `RUSTDOCFLAGS=-D warnings` doc checks, `--locked` across all Cargo steps, and scoped workflow `permissions`.
- Added static Linux musl release assets (`oa-linux-x86_64-musl.tar.gz`, `oa-linux-aarch64-musl.tar.gz`), packaged `CHANGELOG.md` in release archives, and sorted `SHA256SUMS.txt` deterministically.

## v0.10.0

- Added native Linux `LD_PRELOAD` peak-live heap tracking (`--heap-track` and `--diff-svg`), `pahole -P` DWARF struct-padding inspection, dual-axis wall+RSS Pareto SVG charts, and `oa compare --git <rev>[..<rev2>]` detached worktree comparisons.
- Added zero-config `oa discover`, deterministic benchmark synthesis (`oa benchgen`), autonomous `oa run` loop, `oa verify`, `oa demo`, `oa doctor`, and `oa setup`.
- Published the 12-tool stdio JSON-RPC 2.0 MCP server (`oa mcp`), reusable `action.yml`, and cross-platform Peak RSS support across Linux, macOS, and Windows under `#![forbid(unsafe_code)]`.
