# Changelog

All notable changes to `oa` are documented in this file.

## [0.24.0] - 2027-01-01

### Multi-format and file export parity for `oa doctor` and `oa discover`
- Added `DoctorFormat` (`text`, `json`, `md`/`markdown`, `csv`), `render_doctor_text`, `render_doctor_markdown`, and strict RFC 4180 `render_doctor_csv` in `src/doctor.rs`, plus `DiscoverFormat`, `render_discover_text`, `render_discover_markdown`, and `render_discover_csv` in `src/discover.rs` (reusing `session::escape_csv_field` and `session::format_md_code_span`).
- Added `--format <text|json|md|csv>`, `--markdown`/`--md`, `--csv <FILE>`, `-o`/`--out <FILE>`, and `--json` parity to `oa doctor` and `oa discover` in `src/main.rs`, and added optional `format` (`json`, `text`, `md`/`markdown`, `csv`) to MCP tools `oa_doctor` and `oa_discover` in `src/mcp.rs` while keeping default JSON output backward-compatible.
- Updated CLI help, all 4 shell completions (`bash`, `zsh`, `fish`, `powershell`), `oa(1)` man page (`2027-01-01`), `README.md`, unit tests, and integration tests (`tests/cli_e2e.rs`, `tests/mcp_protocol.rs`).

## [0.23.0] - 2026-12-30

### Multi-format and CI sidecar export parity for `oa verify`
- Added `VerifyFormat` (`text`, `json`, `md`/`markdown`, `csv`, `sarif`, `junit`), `render_verify_text`, `render_verify_markdown`, `render_verify_markdown_with_footer`, `render_verify_csv`, and `render_verify_sarif` to `src/session.rs` (sharing `append_eval_sarif_results` with `render_session_sarif`), plus `render_verify_junit` in `src/junit.rs`.
- Added `--format <text|json|md|csv|sarif|junit>`, `--markdown`/`--md`, `--no-footer`, `--csv <FILE>`, `--sarif <FILE>`, `--junit <FILE>`, and `-o`/`--out <FILE>` to `oa verify` in `src/main.rs` while preserving exit code `2` when verification fails.
- Added optional `format` and `no_footer` parameters to MCP tool `oa_verify` in `src/mcp.rs` while keeping default JSON output backward-compatible.
- Updated `oa verify` help, all 4 shell completions (`bash`, `zsh`, `fish`, `powershell`), `oa(1)` man page, `README.md`, unit tests, and integration tests (`tests/cli_e2e.rs`, `tests/mcp_protocol.rs`).

## [0.22.0] - 2026-12-25

### Filtered `oa ledger` queries and CSV/Markdown/file export parity
- Added `--format <text|json|md|markdown|csv>`, `--decision <all|keep|revert>` (`--kept`, `--reverted`), `--pareto`, `--limit <N>`, `--csv <FILE>`, and `-o`/`--out <FILE>` to `oa ledger` (`LedgerFormat`, `LedgerDecision`, `LedgerQuery`, `filter_ledger_response`, `render_ledger_text`, `render_ledger_markdown`, `render_ledger_csv` in `src/session.rs` and `src/main.rs`).
- Added optional `format`, `decision`, `pareto_only`, and `limit` parameters to MCP tool `oa_ledger` in `src/mcp.rs` while keeping default full-JSON output backward-compatible.
- Updated CLI help, all 4 shell completions (`bash`, `zsh`, `fish`, `powershell`), the `oa(1)` man page, `README.md`, and integration tests (`tests/cli_e2e.rs`, `tests/mcp_protocol.rs`).

## [0.21.0] - 2026-12-22

### Complete `--format`, `--csv`, and `-o/--out` parity for `oa bisect`
- Added `BisectFormat` (`text`, `json`, `md`/`markdown`, `csv`, `html`), `render_bisect_text`, and strict RFC 4180 `render_bisect_csv` (with non-finite float guards and `escape_csv_field`) to `src/bisect.rs`.
- Added `--format <text|json|md|csv|html>`, `--csv <FILE>`, and `-o`/`--out <FILE>` to `oa bisect` in `src/main.rs` (creating missing parent directories across `--markdown`, `--csv`, `--html`, and `-o`/`--out`), and wired `format` and `theme` into MCP tool `oa_bisect` (`src/mcp.rs`).
- Updated CLI help, all 4 shell completions (`bash`, `zsh`, `fish`, `powershell`), the `oa(1)` man page, `README.md`, and tests (`tests/cli_e2e.rs`, `tests/mcp_protocol.rs`).

## [0.20.0] - 2026-12-17

### Per-run `--cleanup` hook across CLI, `oa.toml` suite, and MCP
- Added per-run `--cleanup <CMD>` teardown hooks (`cleanup` in `oa.toml` `[defaults]` and `[[bench]]`, `cleanup_cmd` or `cleanup` in MCP tools) across `init`, `run`, `compare` (including `--matrix`, `--git`, `--git-refs`, `--save-snapshot`, and `--baseline-snapshot`), `suite`, and `bisect`, executed after each probe, warmup, profile, and timed iteration outside wall-clock and peak-RSS measurement.
- In `init` and `evaluate`, `--cleanup` runs after output-file SHA-256 capture, oracle checks, and `verify_equivalence` so equivalence verification sees the generated files first; when a benchmark command exits non-zero or errors, `--cleanup` is still attempted best-effort without masking the benchmark failure.
- Added `runner::normalize_cleanup_cmd`, `runner::run_cleanup_cmd`, and `runner::run_command_with_hooks`, updated CLI help, all 4 shell completions (`bash`, `zsh`, `fish`, `powershell`), the `oa(1)` man page, `README.md`, and added `tests/cleanup_hook.rs`.

## [0.19.0] - 2026-12-12

### Per-run `--prepare` hook across CLI, `oa.toml` suite, and MCP
- Added per-run `--prepare` hooks (`prepare` in `oa.toml` and MCP) across CLI comparison, suite execution, and MCP tools so stateful workloads can reset files, caches, or databases cleanly before every timed iteration (#51).
- Updated `README.md` and `BENCHMARKS.md` with newly merged upstream results (`gabime/spdlog#3718`, `dandavison/delta#2368`, and `boykopovar/AnyPS5#28223`).

## [0.18.0] - 2026-12-05

### Per-run `--timeout` guard and release workflow updates
- Added per-run `--timeout` timeouts (`timeout_secs` in `oa.toml` and MCP) to the runner itself, CLI execution commands, suite definitions, and MCP tools, so any hanging build, test suite, or benchmark is killed (#50).
- Switched the macOS release machine to `macos-15-intel` with `workflow_dispatch` tag back-filling, and made `slow.py` less sensitive to the occasional slow test times seen on the macOS runner (#47).
- Updated `README.md` and `BENCHMARKS.md` for changes merged in `sharkdp/bat#4165` (#48, #49).

## [0.17.0] - 2026-11-30

### Ranked matrix CSV export and compact `oa suite --summary`
- Added strict RFC 4180 ranked matrix CSV export (`render_matrix_summary_csv` emitting `rank,label,command,median_ms,p95_ms,iqr_ms,cv_pct,peak_rss_kib,speedup_vs_baseline,ci95_low,ci95_high,mann_whitney_p,verdict,rss_delta_pct,outputs_identical`) via `--format csv` and sidecar `--summary-csv <FILE>` on `oa compare --matrix` and `oa compare --git-refs` (preserving raw-samples `--csv <FILE>` compatibility with non-finite float guards), and added `format` (`json`, `md`, `csv`, `sarif`, `junit`) on MCP tool `oa_compare_matrix` (#44).
- Added compact `oa suite --summary` (`SuiteSummary`, `summarize_suite`) across `text`, `json`, `md`, and `csv` (including `--csv <FILE>` sidecar and MCP `oa_suite` `summary: true`), reporting pass/fail/regressed/budget/mismatch/error/skipped counts, geometric mean speedup across all passing benchmarks, worst regression, and max RSS delta while preserving exit code `2` and `--fail-fast` early-stop behavior (#44).

### Dry-run `oa suite --list` manifest inventory and `oa snapshot-info --sort-by`
- Added `oa suite --list` (`list_suite`, `SuiteListReport`, and MCP `oa_suite` `list_only: true`) to strictly parse and validate `oa.toml` (checking duplicate benchmark names, empty commands, invalid budgets/thresholds/runs, and `--filter`/`--tag` selection) without executing any commands, emitting resolved benchmark inventory across `text`, `json`, `md`, and RFC 4180 `csv` (#45).
- Added deterministic `oa snapshot-info --sort-by <name|median|rss|timestamp|none>` (`SnapshotInfoSort`, backward-compatible `--sort` alias) sorting multi-snapshot tables across `text`, `json`, `md`, and `csv`, synced across Bash/Zsh/Fish/PowerShell completions, `oa man` (0 groff warnings at `65n`/`78n`/`80n`), `README.md`, Python `csv.reader` CLI E2E checks, and fuzz invariants (#45).

## [0.16.0] - 2026-11-30

### Offline `oa snapshot-diff`, MCP tool #20, and `oa suite` CSV export
- Added `oa snapshot-diff <BASE_SNAPSHOT> <CAND_SNAPSHOT>` (`src/trend.rs`, `src/main.rs`) to compare two saved benchmark snapshot JSON files offline without executing commands, reusing `oa`'s Mann-Whitney U p-value, deterministic 2,000-resample 95% bootstrap CI, Peak RSS delta, stdout SHA-256 verification (`--check-output`), wall and RSS regression guardrails (`--min-speedup`, `--min-effect-pct`, `--max-regression-pct`, `--max-wall-regression`, `--max-rss-pct`, `--max-rss-regression`, `--fail-on-regression` exiting code 2 on `Slower`), and cross-host or differing-command warnings (#41).
- Supported all nine output formats (`--format text|json|md|markdown|html|junit|sarif|csv|svg`), `--theme auto|dark|light`, `-o|--out <FILE>`, `--no-footer`, and simultaneous sidecars (`--html`, `--junit`, `--sarif`, `--csv`, `--svg`) on `oa snapshot-diff`, and exposed MCP tool #20 (`oa_snapshot_diff`) in `src/mcp.rs` (#41).
- Added strict RFC 4180 CSV export to `oa suite` (`--format csv` and `--csv <FILE>` sidecar via `render_suite_csv` with `escape_csv_field` and non-finite float sanitization) and wired `"csv"` format into MCP tool `oa_suite`, synced across Bash/Zsh/Fish/PowerShell completions, `oa man`, and `README.md` (#41).

### Offline `oa snapshot-info` and `oa profile-diff` CSV export
- Added `oa snapshot-info <SNAPSHOT_OR_DIR...>` (`src/trend.rs`, `src/main.rs`) to inspect metadata, sample distributions (median, p95, IQR, CV%), Peak RSS, output SHA-256 hashes (truncated in text, full in JSON and CSV), host CPU metadata, and ISO-8601 timestamps across one or more saved snapshot JSON files or directories of `.json` snapshots offline, with `--sort none|time|name`, `--format text|json|md|markdown|csv`, `-o|--out <FILE>`, `--csv <FILE>`, and `--json` (#42).
- Added RFC 4180 CSV export to `oa profile-diff` (`--format csv` and `--csv <FILE>` sidecar via `render_profile_diff_csv` emitting `frame,baseline_pct,candidate_pct,delta_pct,baseline_samples,candidate_samples,status`) and wired `"csv"` into MCP tool `oa_profile_diff`, synced across Bash/Zsh/Fish/PowerShell completions, `oa man`, `README.md`, Python `csv.reader` CLI E2E checks, and fuzz invariants (#42).

## [0.15.0] - 2026-11-30

### Standards-compliant JUnit XML reports and GitHub Action `junit-path`
- Added a zero-dependency XML 1.0 JUnit renderer (`src/junit.rs`) with strict XML 1.0 entity escaping, illegal control-character stripping (`0x00..0x08`, `0x0B`, `0x0C`, `0x0E..0x1F`, `0xFFFE`, `0xFFFF`), non-finite float guards, and deterministic `<testsuites>/<testsuite>/<testcase>` output with `<properties>` (wall speedup, RSS delta, 95% CI, Mann-Whitney p-value, output SHA-256) and `<failure type="OA001..OA005">` / `<skipped>` elements (#38).
- Wired `--format junit` and sidecar `--junit <FILE>` across `oa compare` (including new `--matrix`, `--format`, and `-o|--out`), `oa suite` (recording filtered-out, dry-run, and fail-fast benchmarks as `<skipped>`), `oa trend`, and `oa report`, plus `format: "junit"` on MCP tool `oa_suite`, synced across Bash/Zsh/Fish/PowerShell completions, `oa man`, and `README.md` (#38).
- Extended `action.yml` with zero-injection `junit-path` input and output wired strictly through `env: OA_JUNIT_PATH` across `verify`, `suite`, `compare`, `git-compare`, `baseline-snapshot`, and `save-snapshot` modes, backed by Python `xml.etree.ElementTree` CLI E2E validation and 1,500-case adversarial JUnit fuzz tests (#38).

### Complete `oa trend` export parity and streaming `oa profile-diff` speedup
- Added SARIF 2.1.0 output (`--format sarif`, `render_trend_sarif`) to `oa trend` emitting `OA001` (wall regression), `OA002` (peak RSS regression), and `OA003` (stdout SHA-256 divergence warning) findings with per-snapshot artifact URIs, hardened RFC 4180 CSV non-finite float sanitization, added `--csv`, `--html`, and `--sarif` sidecars alongside `--junit`, exposed `format` and `theme` on MCP tool `oa_trend`, and updated Bash/Zsh/Fish/PowerShell completions and `oa man` (#39).
- Optimized `oa profile-diff` (`src/profile_diff.rs`) with a 64 KiB chunked streaming folded-stack reader, zero-unsafe `FxHashMap` with borrowed `&str` cache-hit lookups, reusable frame-offset buffer with inline <=24-frame deduplication, fast ASCII unsigned integer count parsing, direct folded-to-folded diffing, two-pointer sorted `BTreeMap` merging, and `O(N + K log K)` `select_nth_unstable_by` top-K selection (#39).
- Verified with `oa compare --pairs 9 --warmup 2 --check-output` on a 60,000-line / 360k-frame folded-stack pair (2 x 8.9 MB, 100% SHA-256 identical across HTML, JSON, and text): `--metric wall` improved from `90.02 ms` to `21.95 ms` (`4.16x` paired, 95% CI `[4.08x, 4.20x]`, `p = 0.0004`, Peak RSS `-13.3%`), while `--metric pareto --heap-track` reduced peak live heap by `93.4%` (`9,593.2 KiB` -> `634.4 KiB`) and total heap churn by `98.7%` (`87,039.2 KiB` -> `1,139.3 KiB`) (#39).

## [0.14.0] - 2026-11-30

### Side-by-side profile hotspot diffing (`oa profile-diff`) and host stability audit (`env_audit`)
- Added `oa profile-diff <BASE> <CAND>` (`src/profile_diff.rs`) supporting both `oa profile` JSON reports (`ProfileResponse` and `ProfileReport`) and standard collapsed/folded stack files (`funcA;funcB 42`) with per-stack recursive frame deduplication, exact self and inclusive counts, percentage-point deltas (`+pp`/`-pp`), status classification (`regressed`, `improved`, `added`, `removed`, `unchanged`), `--top`, `--min-delta`, `--inclusive`, `--format text|json|md|html`, `--theme dark|light`, and `-o|--out`, backed by diverging SVG delta charts (`src/svg.rs`), offline zero-JS dark/light HTML diff tables with inline SVG delta bars (`src/html.rs`), and MCP tool #18 (`oa_profile_diff`) (#34).
- Added cross-platform host environment stability auditing (`src/env_audit.rs`) checking Linux CPU scaling governors (`powersave`/`schedutil`/mixed), Intel `no_turbo` and `cpufreq/boost` state, 1-minute `/proc/loadavg` vs logical CPUs (>70%), `/proc/meminfo` available memory headroom (<512 MiB or <10%), and CI/container/hypervisor/DMI virtualization markers; surfaced findings in `oa doctor` (text and `--json`) and attached backward-compatible `#[serde(default)]` `env_warnings` to `CompareResult`, `CompareMatrixResult`, and `BenchmarkSnapshot` (#34).
- Fixed Windows backslash path handling in `src/profiler.rs` (`split_shell_words` and `contains_unquoted_shell_operator`) so unquoted `\` stays a literal path separator on Windows and quoted/UNC paths follow Win32 `CommandLineToArgvW` escaping rules, and added a 1,500-case deterministic fuzz suite covering malformed folded stacks, profile JSONs, and environment audit inputs (#34).

### Declarative multi-benchmark suite (`oa suite`) and `oa.toml` performance budgets
- Added a zero-dependency strict TOML subset parser and declarative suite runner (`src/suite.rs`, `oa suite [CONFIG]`) supporting `[defaults]`, `[defaults.env]`, repeatable `[[bench]]`, `[bench.env]`, inline `env = { ... }` tables, multiline `tags` arrays, baseline commands or `baseline_snapshot` files, absolute `max_wall_ms` and `max_rss_kib` budgets, duplicate/unknown key checks, and 1-based line-numbered error diagnostics (#35).
- Added `--filter <NAME_OR_GLOB>`, `--tag <TAG>`, `--dry-run`, `--fail-fast`, `--save-snapshots <DIR>` (saving per-benchmark candidate `<DIR>/<name>.json` snapshots for `oa trend`), `--format text|json|md|html|sarif`, `--theme dark|light`, `-o|--out`, diverging suite SVG charts, offline HTML dashboards, SARIF 2.1.0 export with rule `OA005` (`BudgetExceeded`), MCP tool #19 (`oa_suite`), exit code 2 on any gate failure, and a 1,600-case malformed `oa.toml` and adversarial render fuzz suite (#35).

### PowerShell completions, starter `oa.toml` generator, and `action.yml` suite mode
- Added native PowerShell completions (`oa completions powershell` and `pwsh` alias) generating a `Register-ArgumentCompleter -Native -CommandName oa` script across all subcommands, flags, and context-aware enum values, synced across Bash/Zsh/Fish completions, CLI help, and `oa man` (#36).
- Added `oa suite --init [PATH] [--force]` to write a documented starter `oa.toml` that immediately passes `oa suite --dry-run` (refusing to clobber existing files unless `--force` is passed), plus sidecar `--html <FILE>` and `--sarif <FILE>` flags on `oa suite` so CI runs execute benchmarks once while emitting JSON, HTML, and SARIF 2.1.0 together (#36).
- Extended the SHA-256-verified composite `action.yml` with zero-injection `mode: suite` support (`suite-config`, `suite-filter`, `suite-tag`, `suite-fail-fast`, and `save-snapshots-dir` passed strictly via `env:`), step summary tables, and static security invariant tests (#36).

## [0.13.0] - 2026-11-30

### Portable benchmark snapshots and longitudinal `oa trend`
- Added versioned portable JSON benchmark snapshots (`schema_version = 1`, UTC ISO-8601 `created_at`, label, command, `git_sha`, host metadata, raw `wall_ms` and `peak_rss_kib` samples, summary stats, and `stdout_sha256`) via `oa compare --save-snapshot <FILE>`, `oa compare --baseline-snapshot <FILE>`, and `--label <TEXT>`, supporting single-command capture (`oa compare --save-snapshot main.json -- <CMD>`), baseline export during 2-way or `--git` comparisons, and candidate gating against a stored snapshot with `--check-output` SHA-256 verification and `--fail-on-regression` (#31).
- Added `oa trend <SNAPSHOT_OR_DIR> ...` (`--sort time|name|none`, `--metric wall|rss|pareto`, `--threshold`, `--alpha`, `--fail-on-regression`, `--format text|json|md|csv|html`, `--theme dark|light`, `-o|--out`) computing baseline-relative and step-to-step wall/RSS deltas with Mann-Whitney U p-values, 95% bootstrap CIs, regression exit code 2, and offline dark/light HTML reports with embedded inline SVG sparklines, plus Bash/Zsh/Fish completions, `oa man` updates, and a 1,500-case malformed snapshot and trend fuzz test (#31).

### 17-tool MCP server and upgraded GitHub Action
- Expanded `oa mcp` from 14 to 17 stdio JSON-RPC 2.0 tools by adding `oa_compare_matrix` (multi-candidate `candidates` or `git_refs` + `bench` cyclic round-robin matrix), `oa_bisect` (`O(log N)` statistical `good..bad` git regression bisection), and `oa_trend` (longitudinal snapshot trend analysis), and additively extending `oa_compare` with `baseline_snapshot`, `save_snapshot`, and `label` (#32).
- Upgraded `action.yml` with optional `sarif-path`, `html-path`, `baseline-snapshot`, `save-snapshot`, and `label` inputs and `sarif-path`, `html-path`, and `snapshot-path` outputs wired via `env:` without shell interpolation, supporting SARIF 2.1.0 and offline HTML export in `verify`, `compare`, and `git-compare` modes as well as single-command snapshot capture and snapshot-baseline gating (#32).

### Self-dogfooded performance and memory optimizations
- Replaced the `O(K^2)` Pareto frontier scan in `src/session.rs` with an `O(K log K)` 2D skyline sweep and `HashSet<u32>` membership lookups, streamed `ledger.jsonl` via `BufReader`, streamed `ledger` and JSON/Markdown/CSV/HTML report output via `BufWriter` and single-pass `std::fmt::Write`, replaced allocating `sort_by` calls in `src/stats.rs` bootstrap resampling with in-place `select_nth_unstable_by` and `sort_unstable_by` (bit-for-bit IEEE-754 parity), and cached canonicalized file paths in Linux `perf` and V8 `.cpuprofile` parsers (#30).
- Verified on `oa` itself with `oa compare --metric pareto --check-output --pairs 15` (100% byte-for-byte SHA-256 identical across every workload): Pareto-dense 10k ledger `oa report --format html` improved from `59.51 ms` to `27.69 ms` (`2.12x` paired, 95% CI `[2.04x, 2.16x]`, `p = 0.0000`, Peak RSS `34296 KiB` -> `27160 KiB` / `-20.8%`, traced heap allocations `273,019` -> `85,142` / `-68.8%`); 25k-entry ledger `oa ledger` improved from `81.21 ms` to `38.60 ms` (`2.10x`, `p = 0.0000`, `-12.9%` RSS); `oa report --format md` improved from `93.84 ms` to `45.98 ms` (`2.05x`, `p = 0.0000`); `oa report --format html` improved from `93.32 ms` to `47.62 ms` (`1.96x`, `p = 0.0000`, `-23.6%` RSS); and `oa ledger --json` improved from `101.46 ms` to `53.95 ms` (`1.80x`, `p = 0.0000`, Peak RSS `62008 KiB` -> `31480 KiB` / `-49.2%`) (#30).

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
