#![forbid(unsafe_code)]

use std::env;
use std::fs::{self, File};
use std::io::{self, BufWriter, Write};
use std::process::ExitCode;

use oa::autorun::{run_autonomous_loop, AutoRunParams};
use oa::benchgen::{generate_benchmark, BenchGenParams};
use oa::bisect::{
    bisect_regression, render_bisect_csv, render_bisect_markdown, render_bisect_text, BisectFormat,
    BisectParams,
};
use oa::completions::{generate_completions, Shell};
use oa::demo;
use oa::discover::{
    discover_repo, render_discover_csv, render_discover_markdown, render_discover_text,
    DiscoverFormat,
};
use oa::doctor::{
    self, render_doctor_csv, render_doctor_markdown, render_doctor_text, DoctorFormat,
};
use oa::guard::{hash_prefix, EquivalencePolicy};
use oa::html::{
    render_bisect_html, render_compare_html, render_matrix_html, render_profile_diff_html,
    render_suite_html, render_trend_html,
};
use oa::junit::{
    render_compare_junit, render_matrix_junit, render_suite_junit, render_trend_junit,
    render_verify_junit,
};
use oa::manpage::generate_manpage;
use oa::mcp;
use oa::profile_diff::{
    render_profile_diff_csv, render_profile_diff_markdown, render_profile_diff_text,
    run_profile_diff, ProfileDiffFormat, ProfileDiffParams,
};
use oa::runner::{
    normalize_cleanup_cmd, normalize_prepare_cmd, parse_timeout_secs, ScopedCommandTimeout,
};
use oa::session::{
    checkpoint_session, clean_session, compare_commands_with_snapshot, compare_git_matrix,
    compare_git_revs_with_snapshot, compare_matrix, evaluate_session, export_diff,
    filter_ledger_response, get_ledger, init_session, parse_env_pair, profile_session,
    render_compare_csv, render_compare_markdown_with_footer, render_compare_sarif,
    render_csv_report, render_html_report, render_junit_report, render_ledger_csv,
    render_ledger_markdown, render_ledger_text, render_markdown_report, render_matrix_csv,
    render_matrix_markdown_with_footer, render_matrix_sarif, render_matrix_summary_csv,
    render_sarif_report, render_svg_report, render_verify_csv, render_verify_markdown_with_footer,
    render_verify_sarif, render_verify_text, session_status, verify_session, CheckpointAction,
    CheckpointParams, CompareGitMatrixParams, CompareGitParams, CompareMatrixParams, CompareParams,
    EvalVerdict, EvaluateParams, InitParams, LedgerDecision, LedgerFormat, LedgerQuery,
    MetricTarget, ProfileParams, VerifyFormat, VerifyParams,
};
use oa::setup;
use oa::stats::BenchVerdict;
use oa::suite::{
    init_suite_config, list_suite, render_suite_csv, render_suite_list_csv,
    render_suite_list_markdown, render_suite_list_text, render_suite_markdown, render_suite_sarif,
    render_suite_summary_csv, render_suite_summary_markdown, render_suite_summary_text,
    render_suite_text, run_suite, summarize_suite, SuiteFormat, SuiteRunParams,
};
use oa::svg::{
    render_compare_svg, render_heap_diff_svg, render_matrix_svg, render_profile_diff_svg, SvgTheme,
};
use oa::trend::{
    capture_snapshot, compare_against_snapshot, diff_snapshots, inspect_snapshots,
    render_snapshot_diff_text, render_snapshot_info_csv, render_snapshot_info_markdown,
    render_snapshot_info_text, render_trend_csv, render_trend_markdown, render_trend_sarif,
    render_trend_text, run_trend, save_snapshot, CaptureSnapshotParams, CompareSnapshotParams,
    SnapshotDiffFormat, SnapshotDiffParams, SnapshotInfoFormat, SnapshotInfoSort, TrendFormat,
    TrendParams, TrendSort,
};

const HELP: &str = "\
oa - Optimize Anything: cross-language profiling, equivalence-gated benchmarking, and MCP harness

USAGE:
  oa <COMMAND> [OPTIONS]

COMMANDS:
  init        Initialize an optimization session (locks tests, snapshots baseline, runs initial profile)
  discover    Zero-config repo scanner: infer languages, build/test commands, and benchmark candidates
  benchgen    Synthesize and verify a deterministic benchmark harness when a repo has none
  run         Autonomous optimization loop: discover/benchgen -> profile -> agent -> evaluate -> keep/revert
  profile     Profile current code, classify bottleneck, and optionally diff hotspots
  profile-diff Compare two profile artifacts (oa profile JSON or folded stacks) side-by-side
  evaluate    Run Cheat Guard, tests, equivalence check, and interleaved A/B benchmark (alias: bench)
  checkpoint  Keep a verified optimization or revert to best and log a dead end
  verify      Fresh end-to-end verification of HEAD vs baseline (CI / PR gate, non-zero exit on fail)
  status      Inspect live session health, Cheat Guard locks, cumulative gain, and diff stat
  ledger      Inspect the experiment ledger, Pareto frontier, and dead ends
  report      Generate a PR-ready Markdown, JSON, HTML, CSV, SARIF 2.1.0, JUnit XML, or SVG report
  diff        Export the clean unified patch between refs/oa/baseline and refs/oa/best
  clean       Remove .oa/ shadow worktrees and session state (preserves working tree edits)
  compare       Standalone interleaved A/B, snapshot, or multi-candidate matrix comparison
  snapshot-diff Offline statistical diff of two saved benchmark JSON snapshots (no command execution)
  snapshot-info Inspect metadata and statistics of 1+ saved benchmark JSON snapshots offline
  suite         Run a declarative multi-benchmark suite and budgets from oa.toml
  trend         Analyze longitudinal performance and RSS trends across saved benchmark snapshots
  bisect      Statistically bisect a git commit range to pinpoint the first regressing commit
  demo        Run a 4-second self-contained live demo (Cheat Guard, Equivalence Gate, verified speedup)
  doctor      Inspect local profilers (Python, Node, Go, perf, sample), RSS, and agent configs
  setup       Register the oa MCP server and SKILL.md for Claude Code, Antigravity, Cursor, Codex, Gemini CLI
  completions Generate bash, zsh, fish, or powershell shell completions
  man         Generate a Unix man(1) roff manual page for oa
  mcp         Run the stdio JSON-RPC 2.0 MCP server

Run 'oa <COMMAND> --help' or 'oa help <COMMAND>' for command-specific options.
";

fn print_subcommand_help_if_known(cmd: &str) -> bool {
    match cmd {
        "init" => println!(
            "USAGE:\n  oa init --bench <CMD> [OPTIONS]\n\nOPTIONS:\n  --bench <CMD>                  Benchmark command to optimize (required)\n  --test <CMD>                   Test suite command required before keeping changes\n  --build <CMD>                  Build command run before profiling/evaluating\n  --prepare <CMD>                Shell command run before each warmup and timed run (not timed)\n  --cleanup <CMD>                Shell command run after each warmup and timed run (not timed)\n  --profile-cmd <CMD>            Optional command for profiling (defaults to --bench)\n  --metric <wall|rss|pareto>     Primary metric: wall (ms, default), rss (KiB), or pareto (joint wall+RSS)\n  --max-rss-regression <RATIO>   Reject if peak RSS exceeds RATIO x reference (e.g. 1.05 = +5%)\n  --max-wall-regression <RATIO>  Reject if wall time exceeds RATIO x reference (e.g. 1.05 = +5%)\n  --output-file <PATH>           Output file path whose SHA-256 must match baseline (repeatable)\n  --lock <PATH>                  Extra file locked by Cheat Guard (repeatable)\n  --no-auto-lock                 Disable automatic locking of tracked test/bench files\n  --ignore-line <SUBSTR>         Ignore lines containing substring during equivalence check (repeatable)\n  --oracle <CMD>                 External oracle command used instead of SHA-256 equivalence\n  --min-speedup <RATIO>          Minimum 95% CI lower bound to accept (default 1.03)\n  --alpha <P>                    Mann-Whitney U alpha threshold (default 0.01)\n  --warmup <N>                   Warmup runs/pairs (default 2)\n  --pairs <N>                    Interleaved A/B pairs (default 10)\n  --pin-core <ID>                Pin benchmark runs to Linux CPU core via taskset\n  --allow-dirty                  Allow starting on a dirty working tree\n  --path <DIR>                   Target repository directory\n  --json                         Emit raw JSON output"
        ),
        "profile" => println!(
            "USAGE:\n  oa profile [CMD] [OPTIONS]\n\nOPTIONS:\n  --cmd <CMD>                                                Standalone command to profile (or pass CMD positionally)\n  --mode <auto|python|node|go|perf|sample|native|heaptrack>  Profiler backend (default auto)\n  --heap-track                                               Linux: attach native LD_PRELOAD peak-live heap interposer\n  --top <N>                                                  Max hotspots (default 10)\n  --diff-from <baseline|best>                                Compare hotspot self-time against baseline or best\n  --svg <FILE>                                               Write diverging hotspot diff SVG (with --diff-from)\n  --theme <dark|light>                                       SVG color theme (default dark)\n  --skip-build                                               Skip build_cmd before profiling\n  --timeout <SECS>                                           Kill any command run exceeding SECS (e.g. 5, 0.5, 500ms)\n  --path <DIR>                                               Target repository directory\n  --json                                                     Emit raw JSON output"
        ),
        "profile-diff" => println!(
            "USAGE:\n  oa profile-diff <BASE> <CAND> [OPTIONS]\n\nOPTIONS:\n  --top <N>                              Maximum hotspots displayed (default 20)\n  --min-delta <PP>                       Minimum absolute percentage-point delta to display (default 0.5)\n  --inclusive                            Compare inclusive/cumulative share instead of self share\n  --format <text|json|md|csv|html>       Output format (default text; md/markdown accepted)\n  --csv <FILE>                           Also write RFC 4180 CSV report to FILE\n  --theme <auto|dark|light>              Color theme for --format html (default dark)\n  -o, --out <FILE>                       Write diff report to FILE instead of stdout\n  --json                                 Shorthand for --format json"
        ),
        "evaluate" | "bench" => println!(
            "USAGE:\n  oa evaluate [OPTIONS]\n\nOPTIONS:\n  --against <best|baseline>      Reference worktree to interleave against (default best)\n  --metric <wall|rss|pareto>     Override metric (wall, rss, or pareto)\n  --max-rss-regression <RATIO>   Reject if peak RSS exceeds RATIO x reference (e.g. 1.05)\n  --max-wall-regression <RATIO>  Reject if wall time exceeds RATIO x reference (e.g. 1.05)\n  --pairs <N>                    Override interleaved A/B pairs\n  --warmup <N>                   Override warmup pairs\n  --min-speedup <RATIO>          Override min speedup threshold\n  --alpha <P>                    Override Mann-Whitney alpha\n  --timeout <SECS>               Kill any command run exceeding SECS (e.g. 5, 0.5, 500ms)\n  --path <DIR>                   Target repository directory\n  --json                         Emit raw JSON output"
        ),
        "checkpoint" => println!(
            "USAGE:\n  oa checkpoint (--keep | --revert) --hypothesis <TEXT> [OPTIONS]\n\nOPTIONS:\n  --keep                 Keep verified working tree as refs/oa/best\n  --revert               Revert working tree to refs/oa/best and record dead end\n  --hypothesis <TEXT>    Short description of the change (required)\n  --dead-end <TEXT>      Reason a reverted experiment failed\n  --force                Override a non-KEEP_RECOMMENDED verdict (never overrides Cheat Guard)\n  --path <DIR>           Target repository directory\n  --json                 Emit raw JSON output"
        ),
        "ledger" => println!(
            "USAGE:\n  oa ledger [OPTIONS]\n\nOPTIONS:\n  --format <text|json|md|csv>  Output format (default text)\n  --decision <all|keep|revert> Filter entries by checkpoint action (default all)\n  --kept                       Shortcut for --decision keep\n  --reverted                   Shortcut for --decision revert\n  --pareto                     Keep only Pareto-frontier experiments\n  --limit <N>                  Maximum number of entries to show\n  --csv <FILE>                 Also write RFC 4180 CSV ledger to FILE\n  -o, --out <FILE>             Write formatted output to FILE\n  --path <DIR>                 Target repository directory\n  --json                       Shortcut for --format json"
        ),
        "report" => println!(
            "USAGE:\n  oa report [--format md|markdown|json|svg|html|csv|sarif|junit] [--junit <FILE>] [--theme dark|light] [--out <FILE>] [--path <DIR>]"
        ),
        "diff" => println!(
            "USAGE:\n  oa diff [--format patch|json|stat] [--out <FILE>] [--stat] [--path <DIR>] [--json]\n\nExports the unified git diff between refs/oa/baseline and refs/oa/best."
        ),
        "clean" => println!(
            "USAGE:\n  oa clean [--refs] [--path <DIR>] [--json]\n\nRemoves .oa/ shadow worktrees and session files without modifying working tree edits.\nPass --refs to also delete refs/oa/* git references."
        ),
        "discover" => println!(
            "USAGE:\n  oa discover [--path <DIR>] [--format text|json|md|csv] [--markdown|--md] [--csv <FILE>] [-o|--out <FILE>] [--json]\n\nScans a repository to detect languages, build/test commands, and benchmark candidates.\n\nOPTIONS:\n  --path <DIR>                 Repository path (defaults to current working directory)\n  --format <text|json|md|csv>  Output format (default text; md/markdown accepted)\n  --markdown, --md             Shortcut for --format markdown\n  --csv <FILE>                 Also write RFC 4180 CSV candidate summary to FILE\n  -o, --out <FILE>             Write primary output to FILE instead of stdout\n  --json                       Shorthand for --format json"
        ),
        "benchgen" => println!(
            "USAGE:\n  oa benchgen [OPTIONS]\n\nOPTIONS:\n  --target-ms <N>   Target workload duration in ms (default 200)\n  --out <PATH>      Optional relative output path for generated harness\n  --force           Generate a fresh harness even if a benchmark already exists\n  --skip-verify     Skip 3-run SHA-256 determinism verification\n  --path <DIR>      Target repository directory\n  --json            Emit raw JSON output"
        ),
        "run" => println!(
            "USAGE:\n  oa run [OPTIONS]\n\nOPTIONS:\n  --agent <claude|codex|gemini|opencode|cmd>  Agent CLI adapter (default claude)\n  --agent-cmd <CMD>                           Custom command invoked each iteration (receives OA_PROMPT_FILE, OA_ITER)\n  --bench <CMD>                               Benchmark command (auto-discovered or synthesized via oa benchgen if omitted)\n  --test <CMD>                                Test suite command (auto-discovered if omitted)\n  --build <CMD>                               Build command (auto-discovered if omitted)\n  --prepare <CMD>                             Shell command run before each warmup and timed run (not timed)\n  --cleanup <CMD>                             Shell command run after each warmup and timed run (not timed)\n  --profile-cmd <CMD>                         Optional profiler command\n  --heap-track                                Linux: attach native LD_PRELOAD peak-live heap tracker during profiling\n  --metric <wall|rss|pareto>                  Objective metric (default pareto)\n  --max-rss-regression <RATIO>                Max allowed peak RSS ratio vs reference (default 1.05 under pareto)\n  --max-wall-regression <RATIO>               Max allowed wall ratio vs reference (default 1.05 under pareto)\n  --max-iters <N>                             Maximum optimization iterations (default 6)\n  --max-stale <N>                             Stop early after N consecutive non-kept iterations (default 2)\n  --pairs <N>                                 Interleaved A/B pairs per evaluation (default 10)\n  --warmup <N>                                Warmup pairs (default 2)\n  --min-speedup <RATIO>                       Minimum 95% CI lower bound to keep (default 1.03)\n  --alpha <P>                                 Mann-Whitney U alpha (default 0.01)\n  --pin-core <ID>                             Pin benchmark runs to Linux CPU core\n  --timeout <SECS>                            Kill any command run exceeding SECS (e.g. 5, 0.5, 500ms)\n  --allow-dirty                               Allow starting on a dirty working tree\n  --dry-run                                   Initialize, profile, and write iteration 1 prompt without invoking the agent\n  --path <DIR>                                Target repository directory\n  --json                                      Emit raw JSON output"
        ),
        "verify" => println!(
            "USAGE:\n  oa verify [OPTIONS]\n\nOPTIONS:\n  --metric <wall|rss|pareto>                     Override metric (wall, rss, or pareto)\n  --max-rss-regression <RATIO>                   Reject if peak RSS exceeds RATIO x reference\n  --max-wall-regression <RATIO>                  Reject if wall time exceeds RATIO x reference\n  --pairs <N>                                    Interleaved A/B pairs vs baseline (default 15)\n  --warmup <N>                                   Warmup pairs\n  --min-speedup <RATIO>                          Override minimum 95% CI lower bound\n  --alpha <P>                                    Override Mann-Whitney alpha\n  --timeout <SECS>                               Kill any command run exceeding SECS (e.g. 5, 0.5, 500ms)\n  --format <text|json|md|csv|sarif|junit>        Output format (default text; md/markdown accepted)\n  --markdown, --md                               Shorthand for --format md\n  --no-footer                                    Omit the one-line attribution footer from Markdown output\n  --csv <FILE>                                   Also write RFC 4180 CSV verification summary to FILE\n  --sarif <FILE>                                 Also write SARIF 2.1.0 verification report to FILE\n  --junit <FILE>                                 Also write JUnit XML verification report to FILE\n  -o, --out <FILE>                               Write formatted output to FILE instead of stdout\n  --path <DIR>                                   Target repository directory\n  --json                                         Shorthand for --format json"
        ),
        "status" => println!(
            "USAGE:\n  oa status [--path <DIR>] [--json]"
        ),
        "compare" => println!(
            "USAGE:\n  oa compare <CMD_A> <CMD_B> [CMD_C ...] [OPTIONS]\n  oa compare --matrix <CMD_1> <CMD_2> [CMD_3 ...] [OPTIONS]\n  oa compare --git <REV_A>[..<REV_B>] --bench <CMD> [OPTIONS]\n  oa compare --git-refs <R1,R2,R3,...> --bench <CMD> [OPTIONS]\n  oa compare --save-snapshot <FILE> [OPTIONS] -- <CMD>\n  oa compare --baseline-snapshot <FILE> [OPTIONS] -- <CMD>\n\nOPTIONS:\n  --matrix                     Force balanced multi-candidate round-robin matrix mode (auto-enabled for 3+ commands or --git-refs)\n  --git <REV[..REV2]>          Compare git revision vs working tree (or REV1..REV2 in detached worktrees)\n  --git-refs <R1,R2,...>       Compare 2+ comma-separated git revisions in a balanced round-robin matrix\n  --save-snapshot <FILE>       Save baseline (or single-command) benchmark distribution as portable JSON\n  --baseline-snapshot <FILE>   Compare candidate command against a saved baseline JSON snapshot\n  --label <TEXT>               Label recorded in saved snapshot or candidate output\n  --bench <CMD>                Benchmark command to run in each revision or snapshot mode\n  --build <CMD>                Optional build command run once per worktree before timing\n  --prepare <CMD>              Shell command run before each warmup and timed run (not timed)\n  --cleanup <CMD>              Shell command run after each warmup and timed run (not timed)\n  --copy <PATH>                Copy an untracked relative file into detached worktrees (repeatable)\n  --env <KEY=VAL>              Set environment variable for build and benchmark runs (repeatable)\n  --metric <wall|rss|pareto>   Metric to compare: wall (ms, default), rss (peak KiB), or pareto\n  --max-rss-regression <R>     Reject if peak RSS exceeds R x reference\n  --max-wall-regression <R>    Reject if wall time exceeds R x reference\n  --pairs <N>                  Interleaved A/B pairs, snapshot runs, or matrix rounds (default 10)\n  --warmup <N>                 Warmup runs/pairs/rounds (default 2)\n  --min-speedup <RATIO>        Minimum 95% CI lower bound (default 1.03)\n  --alpha <P>                  Mann-Whitney U alpha (default 0.01)\n  --pin-core <ID>              Pin runs to Linux CPU core via taskset\n  --timeout <SECS>             Kill any single command run exceeding SECS (e.g. 5, 0.5, 500ms)\n  --check-output               Fail if stdout SHA-256 differs from baseline or stored snapshot hash\n  --heap-track                 Linux: capture native peak-live heap diff across A and B\n  --fail-on-regression         Exit non-zero (code 2) if verdict is Slower\n  --format <FMT>               Primary output format: text (default), json, md, csv, sarif, or junit\n  -o, --out <FILE>             Write primary formatted output to FILE instead of stdout\n  --markdown                   Emit a paste-ready GitHub Markdown comparison table\n  --no-footer                  Omit the one-line attribution footer from --markdown output\n  --svg <FILE>                 Write a dark/light SVG comparison chart to FILE\n  --diff-svg <FILE>            Write a diverging peak-live heap diff SVG to FILE (requires --heap-track)\n  --html <FILE>                Write a self-contained dark/light HTML report to FILE\n  --theme <auto|dark|light>    Color theme for --svg / --diff-svg / --html (default dark)\n  --csv <FILE>                 Write raw samples as CSV to FILE\n  --summary-csv <FILE>         Write ranked matrix summary as RFC 4180 CSV to FILE\n  --sarif <FILE>               Write SARIF 2.1.0 regression/equivalence report to FILE\n  --junit <FILE>               Write JUnit XML regression/equivalence report to FILE\n  --path <DIR>                 Working directory or git repository path\n  --json                       Emit raw JSON output"
        ),
        "snapshot-diff" => println!(
            "USAGE:\n  oa snapshot-diff <BASE_SNAPSHOT> <CAND_SNAPSHOT> [OPTIONS]\n  oa snapshot-diff --baseline <BASE.json> --candidate <CAND.json> [OPTIONS]\n\nStatistically compares two saved oa benchmark JSON snapshots offline without executing commands.\nExits 0 by default, or 2 when --fail-on-regression is set and the candidate regresses.\n\nOPTIONS:\n  --baseline <FILE>                                     Baseline snapshot JSON path (alternative to 1st positional arg)\n  --candidate <FILE>                                    Candidate snapshot JSON path (alternative to 2nd positional arg)\n  --metric <wall|rss|pareto>                            Metric to compare: wall (ms, default), rss (peak KiB), or pareto\n  --min-speedup <RATIO>                                 Minimum 95% CI lower-bound ratio (default 1.03)\n  --min-effect-pct <PCT>                                Minimum effect size in percent (converts to min-speedup 1 + PCT/100)\n  --max-regression-pct <PCT>                            Fail wall guardrail if candidate median regresses more than PCT percent\n  --max-wall-regression <RATIO>                         Fail wall guardrail if candidate wall exceeds RATIO x baseline (e.g. 1.05)\n  --max-rss-pct <PCT>                                   Fail RSS guardrail if peak RSS regresses more than PCT percent\n  --max-rss-regression <RATIO>                          Fail RSS guardrail if peak RSS exceeds RATIO x baseline (e.g. 1.05)\n  --alpha <P>                                           Mann-Whitney U two-sided alpha threshold (default 0.01)\n  --check-output                                        Fail if baseline and candidate stdout SHA-256 hashes differ\n  --fail-on-regression                                  Exit non-zero (code 2) if verdict is Slower\n  --format <text|json|md|html|junit|sarif|csv|svg>      Primary output format (default text; md/markdown accepted)\n  --html <FILE>                                         Also write a self-contained dark/light HTML report to FILE\n  --junit <FILE>                                        Also write a JUnit XML report to FILE\n  --sarif <FILE>                                        Also write a SARIF 2.1.0 report to FILE\n  --csv <FILE>                                          Also write raw snapshot samples as CSV to FILE\n  --svg <FILE>                                          Also write a dark/light SVG comparison chart to FILE\n  --theme <auto|dark|light>                             Color theme for HTML/SVG output (default dark; auto -> dark)\n  --no-footer                                           Omit the one-line attribution footer from Markdown output\n  -o, --out <FILE>                                      Write primary formatted output to FILE instead of stdout\n  --json                                                Shorthand for --format json"
        ),
        "snapshot-info" => println!(
            "USAGE:\n  oa snapshot-info <SNAPSHOT_OR_DIR...> [OPTIONS]\n\nInspects metadata, timing distributions, Peak RSS, and output SHA-256 hashes for 1 or more saved oa benchmark snapshots offline.\n\nOPTIONS:\n  --sort-by <name|median|rss|timestamp|none>  Deterministic snapshot ordering (alias: --sort; default none)\n  --format <text|json|md|csv>                 Output format (default text; md/markdown accepted)\n  --csv <FILE>                                Also write RFC 4180 CSV summary to FILE\n  -o, --out <FILE>                            Write summary report to FILE instead of stdout\n  --json                                      Shorthand for --format json"
        ),
        "suite" => println!(
            "USAGE:\n  oa suite [CONFIG] [OPTIONS]\n  oa suite --list [CONFIG] [--format text|json|md|csv]\n  oa suite --init [PATH] [--force]\n\nRuns a declarative multi-benchmark suite defined in CONFIG (defaults to oa.toml).\nExits 0 when all gates pass or 2 when any benchmark fails regression, budget, or output-equivalence checks.\n\nOPTIONS:\n  --init                                        Write a documented starter oa.toml (refuses to overwrite without --force)\n  --force                                       Overwrite an existing config file when used with --init\n  --list                                        Validate oa.toml and list configured benchmarks without running commands\n  --config <FILE>                               Path to oa.toml suite config (alternative to positional CONFIG)\n  --filter <NAME_OR_GLOB>                       Run only benchmarks matching name or glob (repeatable)\n  --tag <TAG>                                   Run only benchmarks with TAG (repeatable)\n  --dry-run                                     Validate oa.toml and print execution plan without running commands\n  --fail-fast                                   Stop after the first failing benchmark\n  --timeout <SECS>                              Fallback per-run command timeout (e.g. 5, 0.5, 500ms; oa.toml timeout_secs takes precedence)\n  --prepare <CMD>                               Fallback per-run prepare hook (oa.toml prepare takes precedence)\n  --cleanup <CMD>                               Fallback per-run cleanup hook (oa.toml cleanup takes precedence)\n  --summary                                     Emit compact summary (counts, geomean speedup, worst regression, max RSS delta)\n  --save-snapshots <DIR>                        Save each candidate snapshot to <DIR>/<name>.json for oa trend\n  --format <text|json|md|csv|html|sarif|junit>  Output format (default text; md/markdown accepted)\n  --csv <FILE>                                  Also write RFC 4180 CSV report to FILE\n  --html <FILE>                                 Also write a self-contained dark/light HTML dashboard to FILE\n  --sarif <FILE>                                Also write a SARIF 2.1.0 report to FILE\n  --junit <FILE>                                Also write a JUnit XML report to FILE\n  --theme <auto|dark|light>                     Color theme for HTML output (default dark)\n  -o, --out <FILE>                              Write suite report to FILE instead of stdout\n  --json                                        Shorthand for --format json"
        ),
        "trend" => println!(
            "USAGE:\n  oa trend <SNAPSHOT_OR_DIR...> [OPTIONS]\n\nOPTIONS:\n  --sort <time|name|none>                       Snapshot ordering: time (default), name, or none (CLI order)\n  --metric <wall|rss|pareto>                    Metric tracked for regressions: wall (default), rss, or pareto\n  --threshold <PCT>                             Regression threshold in percent (default 5.0)\n  --alpha <P>                                   Mann-Whitney U two-sided alpha threshold (default 0.05)\n  --fail-on-regression                          Exit non-zero (code 2) if any snapshot regresses past threshold\n  --format <text|json|md|csv|html|sarif|junit>  Output format (default text; md/markdown accepted)\n  --csv <FILE>                                  Also write RFC 4180 CSV report to FILE\n  --html <FILE>                                 Also write a self-contained dark/light HTML report to FILE\n  --sarif <FILE>                                Also write a SARIF 2.1.0 report to FILE\n  --junit <FILE>                                Also write a JUnit XML report to FILE\n  --theme <dark|light>                          Color theme for HTML output (default dark)\n  -o, --out <FILE>                              Write trend report to FILE instead of stdout\n  --json                                        Shorthand for --format json"
        ),
        "bisect" => println!(
            "USAGE:\n  oa bisect --good <REF> --bad <REF> --bench <CMD> [OPTIONS]\n\nOPTIONS:\n  --good <REF>                       Known-good ancestor git revision (required)\n  --bad <REF>                        Known-bad descendant git revision (required)\n  --bench <CMD>                      Benchmark command executed per candidate commit (required)\n  --build <CMD>                      Optional build command executed once per checked-out commit\n  --prepare <CMD>                    Shell command run before each warmup and timed run (not timed)\n  --cleanup <CMD>                    Shell command run after each warmup and timed run (not timed)\n  --runs <N>                         Interleaved good-vs-commit runs per step (default 7, min 4)\n  --warmup <N>                       Interleaved warmup pairs per step (default 1)\n  --threshold <PCT>                  Wall-time regression threshold in percent (default 5.0)\n  --alpha <P>                        Mann-Whitney U two-sided alpha threshold (default 0.05)\n  --max-rss-regression <PCT>         Flag peak RSS regressions exceeding PCT percent\n  --check-output                     Flag stdout SHA-256 divergence from --good as a regression\n  --pin-core <ID>                    Pin runs to Linux CPU core via taskset\n  --timeout <SECS>                   Kill any command run exceeding SECS (e.g. 5, 0.5, 500ms)\n  --copy <PATH>                      Copy an untracked relative file into detached worktrees (repeatable)\n  --env <KEY=VAL>                    Set environment variable for build and benchmark runs (repeatable)\n  --format <text|json|md|csv|html>   Primary output format (default text; md/markdown accepted)\n  --markdown <FILE>                  Also write a Markdown bisection report to FILE\n  --csv <FILE>                       Also write RFC 4180 CSV step history to FILE\n  --html <FILE>                      Also write a self-contained dark/light HTML bisection report to FILE\n  --theme <auto|dark|light>          Color theme for HTML output (default dark)\n  -o, --out <FILE>                   Write primary formatted report to FILE instead of stdout\n  --path <DIR>                       Git repository directory\n  --json                             Shorthand for --format json"
        ),
        "demo" => println!(
            "USAGE:\n  oa demo [--json]\n\nRuns a self-contained 4-second demo in a temporary git repository and cleans up on exit."
        ),
        "doctor" => println!(
            "USAGE:\n  oa doctor [--format text|json|md|csv] [--markdown|--md] [--csv <FILE>] [-o|--out <FILE>] [--json]\n\nInspects local host hardware, profilers, Peak RSS support, environment stability, and coding agent configs.\n\nOPTIONS:\n  --format <text|json|md|csv>  Output format (default text; md/markdown accepted)\n  --markdown, --md             Shortcut for --format markdown\n  --csv <FILE>                 Also write RFC 4180 CSV check/agent/env rows to FILE\n  -o, --out <FILE>             Write primary output to FILE instead of stdout\n  --json                       Shorthand for --format json"
        ),
        "setup" => println!(
            "USAGE:\n  oa setup [--agent all|claude|antigravity|cursor|gemini|codex] [--dry-run] [--json]"
        ),
        "completions" => println!(
            "USAGE:\n  oa completions <bash|zsh|fish|powershell> [--out <FILE>]\n\nGenerates a self-contained shell completion script for bash, zsh, fish, or powershell (alias: pwsh)."
        ),
        "man" => println!(
            "USAGE:\n  oa man [-o|--out <FILE>]\n\nGenerates a groff-clean Unix man(1) roff manual page for oa and writes it to stdout or FILE."
        ),
        "mcp" => println!(
            "USAGE:\n  oa mcp\n\nRuns the stdio JSON-RPC 2.0 MCP server (exposes 20 tools: oa_init, oa_profile, oa_evaluate, oa_checkpoint, oa_ledger, oa_report, oa_status, oa_compare, oa_compare_matrix, oa_bisect, oa_trend, oa_snapshot_diff, oa_profile_diff, oa_suite, oa_verify, oa_diff, oa_discover, oa_benchgen, oa_doctor, oa_clean)."
        ),
        _ => return false,
    }
    true
}

fn print_subcommand_help(cmd: &str) {
    if !print_subcommand_help_if_known(cmd) {
        print!("{HELP}");
    }
}

fn split_flag_arg(arg: &str) -> (&str, Option<&str>) {
    let is_flag_with_eq = (arg.starts_with("--") && arg.len() > 2)
        || (arg.starts_with('-') && arg.len() > 2 && arg.as_bytes().get(2) == Some(&b'='));
    if is_flag_with_eq {
        if let Some((flag, val)) = arg.split_once('=') {
            return (flag, Some(val));
        }
    }
    (arg, None)
}

fn take_val(
    args: &[String],
    idx: &mut usize,
    inline: Option<&str>,
    flag: &str,
) -> Result<String, String> {
    if let Some(val) = inline {
        return Ok(val.to_string());
    }
    *idx += 1;
    args.get(*idx)
        .cloned()
        .ok_or_else(|| format!("missing value for {flag}"))
}

fn reject_bool_value(flag: &str, inline: Option<&str>) -> Result<(), String> {
    if let Some(val) = inline {
        return Err(format!(
            "flag {flag} does not accept a value (got '{flag}={val}')"
        ));
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CompareFormat {
    Text,
    Json,
    Markdown,
    Csv,
    Sarif,
    Junit,
}

impl CompareFormat {
    fn parse_str(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "text" | "table" => Ok(Self::Text),
            "json" => Ok(Self::Json),
            "md" | "markdown" => Ok(Self::Markdown),
            "csv" => Ok(Self::Csv),
            "sarif" => Ok(Self::Sarif),
            "junit" => Ok(Self::Junit),
            other => Err(format!(
                "invalid --format '{other}' for compare: expected text, json, md, markdown, csv, sarif, or junit"
            )),
        }
    }
}

fn write_output_file(file: &str, body: &str, label: &str) -> Result<(), String> {
    if let Some(parent) = std::path::Path::new(file).parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|e| {
                format!(
                    "failed to create directory '{}' for {label}: {e}",
                    parent.display()
                )
            })?;
        }
    }
    fs::write(file, body).map_err(|e| format!("failed to write {label} to '{file}': {e}"))
}

fn parse_non_negative_pct(flag: &str, raw: &str) -> Result<f64, String> {
    let v: f64 = raw
        .parse()
        .map_err(|_| format!("invalid {flag} value '{raw}'"))?;
    if !v.is_finite() || v < 0.0 {
        return Err(format!(
            "invalid {flag} value '{raw}': must be a finite number >= 0"
        ));
    }
    Ok(v)
}

fn shell_join_tokens(tokens: &[String]) -> String {
    if tokens.len() == 1 {
        return tokens[0].clone();
    }
    tokens
        .iter()
        .map(|t| {
            let needs_quote = t.is_empty()
                || t.bytes().any(|b| {
                    matches!(
                        b,
                        b' ' | b'\t'
                            | b'"'
                            | b'\''
                            | b'$'
                            | b'\\'
                            | b';'
                            | b'|'
                            | b'&'
                            | b'<'
                            | b'>'
                            | b'('
                            | b')'
                    )
                });
            if needs_quote {
                if cfg!(windows) {
                    format!("\"{}\"", t.replace('"', "\\\""))
                } else {
                    format!("'{}'", t.replace('\'', "'\\''"))
                }
            } else {
                t.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn run_cli() -> Result<ExitCode, String> {
    let args: Vec<String> = env::args().collect();
    if args.len() < 2 {
        print!("{HELP}");
        return Ok(ExitCode::SUCCESS);
    }

    let cmd = args[1].as_str();
    match cmd {
        "-h" | "--help" => {
            print!("{HELP}");
            return Ok(ExitCode::SUCCESS);
        }
        "help" => {
            if let Some(sub) = args.get(2) {
                if sub == "-h" || sub == "--help" {
                    print!("{HELP}");
                    return Ok(ExitCode::SUCCESS);
                }
                if !print_subcommand_help_if_known(sub) {
                    return Err(format!("unknown command '{sub}'. Run 'oa --help'."));
                }
            } else {
                print!("{HELP}");
            }
            return Ok(ExitCode::SUCCESS);
        }
        "-V" | "--version" => {
            println!("oa {}", env!("CARGO_PKG_VERSION"));
            return Ok(ExitCode::SUCCESS);
        }
        _ => {}
    }

    let rest = &args[2..];

    match cmd {
        "init" => {
            let mut bench_cmd = None;
            let mut test_cmd = None;
            let mut build_cmd = None;
            let mut prepare_cmd = None;
            let mut cleanup_cmd = None;
            let mut profile_cmd = None;
            let mut metric = MetricTarget::Wall;
            let mut max_rss_regression = None;
            let mut max_wall_regression = None;
            let mut output_files = Vec::new();
            let mut lock_files = Vec::new();
            let mut auto_lock_tests = true;
            let mut ignore_lines = Vec::new();
            let mut oracle_cmd = None;
            let mut min_speedup = 1.03;
            let mut alpha = 0.01;
            let mut warmup = 2usize;
            let mut pairs = 10usize;
            let mut pin_core = None;
            let mut allow_dirty = false;
            let mut path = None;
            let mut as_json = false;

            let mut i = 0;
            while i < rest.len() {
                let (flag, inline) = split_flag_arg(&rest[i]);
                match flag {
                    "-h" | "--help" => {
                        reject_bool_value(flag, inline)?;
                        print_subcommand_help(cmd);
                        return Ok(ExitCode::SUCCESS);
                    }
                    "--bench" => bench_cmd = Some(take_val(rest, &mut i, inline, "--bench")?),
                    "--test" => test_cmd = Some(take_val(rest, &mut i, inline, "--test")?),
                    "--build" => build_cmd = Some(take_val(rest, &mut i, inline, "--build")?),
                    "--prepare" => {
                        let v = take_val(rest, &mut i, inline, "--prepare")?;
                        prepare_cmd = Some(normalize_prepare_cmd(&v)?);
                    }
                    "--cleanup" => {
                        let v = take_val(rest, &mut i, inline, "--cleanup")?;
                        cleanup_cmd = Some(normalize_cleanup_cmd(&v)?);
                    }
                    "--profile-cmd" => {
                        profile_cmd = Some(take_val(rest, &mut i, inline, "--profile-cmd")?)
                    }
                    "--metric" => {
                        let v = take_val(rest, &mut i, inline, "--metric")?;
                        metric = MetricTarget::parse_str(&v)?;
                    }
                    "--max-rss-regression" => {
                        let v = take_val(rest, &mut i, inline, "--max-rss-regression")?;
                        max_rss_regression =
                            Some(v.parse().map_err(|_| {
                                format!("invalid --max-rss-regression value '{v}'")
                            })?);
                    }
                    "--max-wall-regression" => {
                        let v = take_val(rest, &mut i, inline, "--max-wall-regression")?;
                        max_wall_regression =
                            Some(v.parse().map_err(|_| {
                                format!("invalid --max-wall-regression value '{v}'")
                            })?);
                    }
                    "--output-file" => {
                        output_files.push(take_val(rest, &mut i, inline, "--output-file")?)
                    }
                    "--lock" => lock_files.push(take_val(rest, &mut i, inline, "--lock")?),
                    "--no-auto-lock" => {
                        reject_bool_value(flag, inline)?;
                        auto_lock_tests = false;
                    }
                    "--ignore-line" => {
                        ignore_lines.push(take_val(rest, &mut i, inline, "--ignore-line")?)
                    }
                    "--oracle" => oracle_cmd = Some(take_val(rest, &mut i, inline, "--oracle")?),
                    "--min-speedup" => {
                        let v = take_val(rest, &mut i, inline, "--min-speedup")?;
                        min_speedup = v
                            .parse()
                            .map_err(|_| format!("invalid --min-speedup value '{v}'"))?;
                    }
                    "--alpha" => {
                        let v = take_val(rest, &mut i, inline, "--alpha")?;
                        alpha = v
                            .parse()
                            .map_err(|_| format!("invalid --alpha value '{v}'"))?;
                    }
                    "--warmup" => {
                        let v = take_val(rest, &mut i, inline, "--warmup")?;
                        warmup = v
                            .parse()
                            .map_err(|_| format!("invalid --warmup value '{v}'"))?;
                    }
                    "--pairs" => {
                        let v = take_val(rest, &mut i, inline, "--pairs")?;
                        pairs = v
                            .parse()
                            .map_err(|_| format!("invalid --pairs value '{v}'"))?;
                    }
                    "--pin-core" => {
                        let v = take_val(rest, &mut i, inline, "--pin-core")?;
                        pin_core = Some(
                            v.parse()
                                .map_err(|_| format!("invalid --pin-core value '{v}'"))?,
                        );
                    }
                    "--allow-dirty" => {
                        reject_bool_value(flag, inline)?;
                        allow_dirty = true;
                    }
                    "--path" => path = Some(take_val(rest, &mut i, inline, "--path")?),
                    "--json" => {
                        reject_bool_value(flag, inline)?;
                        as_json = true;
                    }
                    _ => return Err(format!("unknown option '{}' for init", rest[i])),
                }
                i += 1;
            }

            let bench_cmd = bench_cmd.ok_or_else(|| "init requires --bench <CMD>".to_string())?;
            let equivalence = if let Some(command) = oracle_cmd {
                EquivalencePolicy::Oracle { command }
            } else if !ignore_lines.is_empty() {
                EquivalencePolicy::Normalized {
                    ignore_substrings: ignore_lines,
                }
            } else {
                EquivalencePolicy::Exact
            };

            let report = init_session(InitParams {
                path,
                bench_cmd,
                test_cmd,
                build_cmd,
                prepare_cmd,
                cleanup_cmd,
                profile_cmd,
                metric,
                max_rss_regression,
                max_wall_regression,
                output_files,
                lock_files,
                auto_lock_tests,
                equivalence,
                min_speedup,
                alpha,
                warmup,
                pairs,
                pin_core,
                allow_dirty,
            })?;

            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?
                );
            } else {
                println!("Initialized oa session in {}", report.repo_root);
                println!(
                    "  Baseline commit : {}",
                    hash_prefix(&report.baseline_commit, 10)
                );
                println!("  Locked files    : {} file(s)", report.locked_files.len());
                println!(
                    "  Baseline timing : {:.2} ms median (p95 {:.2} ms, CV {:.1}%)",
                    report.baseline.timing.median_ms,
                    report.baseline.timing.p95_ms,
                    report.baseline.timing.cv_pct
                );
                if let Some(rss) = report.baseline.peak_rss_kb {
                    println!("  Peak RSS        : {rss} KiB");
                }
                println!(
                    "  Output SHA-256  : {}.. ({} bytes)",
                    hash_prefix(&report.baseline.output_snapshot.stdout_sha256, 16),
                    report.baseline.output_snapshot.stdout_bytes
                );
                println!(
                    "  Profiler        : {} [{}]",
                    report.profile.profiler, report.profile.bottleneck_class
                );
                println!("  Diagnosis       : {}", report.profile.diagnosis);
                if !report.profile.hotspots.is_empty() {
                    println!("  Top hotspots:");
                    for h in report.profile.hotspots.iter().take(5) {
                        println!(
                            "    - {:>5.1}% self ({:>7.2} ms, {:>6} calls)  {}  ({}:{})",
                            h.self_pct, h.self_ms, h.calls, h.function, h.file, h.line
                        );
                    }
                }
                for w in &report.warnings {
                    println!("  Warning: {w}");
                }
            }
            Ok(ExitCode::SUCCESS)
        }
        "profile" => {
            let mut cmd_override = None;
            let mut mode = None;
            let mut top_k = None;
            let mut diff_from = None;
            let mut svg_path = None;
            let mut theme = SvgTheme::Dark;
            let mut skip_build = false;
            let mut heap_track = false;
            let mut timeout_secs = None;
            let mut path = None;
            let mut as_json = false;

            let mut i = 0;
            while i < rest.len() {
                let (flag, inline) = split_flag_arg(&rest[i]);
                match flag {
                    "-h" | "--help" => {
                        reject_bool_value(flag, inline)?;
                        print_subcommand_help(cmd);
                        return Ok(ExitCode::SUCCESS);
                    }
                    "--cmd" => cmd_override = Some(take_val(rest, &mut i, inline, "--cmd")?),
                    "--mode" => mode = Some(take_val(rest, &mut i, inline, "--mode")?),
                    "--top" => {
                        let v = take_val(rest, &mut i, inline, "--top")?;
                        top_k = Some(
                            v.parse()
                                .map_err(|_| format!("invalid --top value '{v}'"))?,
                        );
                    }
                    "--diff-from" => {
                        diff_from = Some(take_val(rest, &mut i, inline, "--diff-from")?)
                    }
                    "--svg" => svg_path = Some(take_val(rest, &mut i, inline, "--svg")?),
                    "--theme" => {
                        let v = take_val(rest, &mut i, inline, "--theme")?;
                        theme = SvgTheme::parse_str(&v)?;
                    }
                    "--skip-build" => {
                        reject_bool_value(flag, inline)?;
                        skip_build = true;
                    }
                    "--heap-track" => {
                        reject_bool_value(flag, inline)?;
                        heap_track = true;
                    }
                    "--timeout" => {
                        let v = take_val(rest, &mut i, inline, "--timeout")?;
                        timeout_secs = Some(parse_timeout_secs(&v)?);
                    }
                    "--path" => path = Some(take_val(rest, &mut i, inline, "--path")?),
                    "--json" => {
                        reject_bool_value(flag, inline)?;
                        as_json = true;
                    }
                    "--" => {
                        let tail = rest[i + 1..].join(" ");
                        if !tail.trim().is_empty() {
                            cmd_override = Some(tail);
                        }
                        break;
                    }
                    other if other.starts_with('-') => {
                        return Err(format!("unknown option '{}' for profile", rest[i]));
                    }
                    pos if cmd_override.is_none() => cmd_override = Some(pos.to_string()),
                    other => return Err(format!("unexpected argument '{other}' for profile")),
                }
                i += 1;
            }

            let _timeout_guard = ScopedCommandTimeout::from_secs(timeout_secs);
            let res = profile_session(ProfileParams {
                path,
                cmd: cmd_override,
                mode,
                top_k,
                diff_from,
                skip_build,
                heap_track,
            })?;
            if let Some(ref file) = svg_path {
                if let Some(ref diff) = res.diff {
                    let svg = render_profile_diff_svg(diff, "CPU Hotspot Diff", theme);
                    fs::write(file, &svg).map_err(|e| {
                        format!("failed to write profile diff SVG to '{file}': {e}")
                    })?;
                } else {
                    return Err(
                        "--svg on `oa profile` requires --diff-from <baseline|best>".to_string()
                    );
                }
            }
            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&res).map_err(|e| e.to_string())?
                );
            } else {
                let p = &res.report;
                println!(
                    "Profile [{}] wall {:.2} ms | class: {}",
                    p.profiler, p.wall_ms, p.bottleneck_class
                );
                println!("Diagnosis: {}", p.diagnosis);
                if let Some(ref c) = p.counters {
                    let ipc = c
                        .ipc
                        .map(|v| format!("{v:.2}"))
                        .unwrap_or_else(|| "n/a".to_string());
                    let bm = c
                        .branch_miss_pct
                        .map(|v| format!("{v:.2}%"))
                        .unwrap_or_else(|| "n/a".to_string());
                    let cm = c
                        .cache_miss_pct
                        .map(|v| format!("{v:.2}%"))
                        .unwrap_or_else(|| "n/a".to_string());
                    println!("HW Cntrs : IPC {ipc} | branch-miss {bm} | cache-miss {cm}");
                }
                if let Some(rss) = p.peak_rss_kb {
                    println!("Peak RSS : {rss} KiB");
                }
                if let Some(alloc) = p.peak_alloc_kb {
                    println!("Peak traced allocations: {:.1} KiB", alloc);
                }
                if !p.hotspots.is_empty() {
                    println!("Hotspots:");
                    for h in &p.hotspots {
                        println!(
                            "  {:>5.1}% self | {:>7.2} ms self | {:>7.2} ms cum | {:>7} calls | {} ({}:{})",
                            h.self_pct, h.self_ms, h.cum_ms, h.calls, h.function, h.file, h.line
                        );
                    }
                }
                if !p.alloc_sites.is_empty() {
                    println!("Top allocation / RSS-growth sites:");
                    for a in p.alloc_sites.iter().take(8) {
                        let fn_label = a
                            .function
                            .as_deref()
                            .map(|f| format!("{f} @ "))
                            .unwrap_or_default();
                        println!(
                            "  {:>8.1} KiB ({:>6} samples)  {}{}:{}",
                            a.size_kb, a.count, fn_label, a.file, a.line
                        );
                    }
                }
                if !p.struct_padding.is_empty() {
                    println!("Packable structs (pahole -P):");
                    for s in &p.struct_padding {
                        println!(
                            "  {}  {}B -> {}B (save {}B, {:.1}%)",
                            s.name, s.current_bytes, s.packed_bytes, s.saved_bytes, s.savings_pct
                        );
                    }
                }
                if let Some(ref d) = res.diff {
                    println!(
                        "Diff vs prior: {:.2} ms -> {:.2} ms ({:+.1}%)",
                        d.before_wall_ms, d.after_wall_ms, d.wall_delta_pct
                    );
                    for c in d.changes.iter().take(6) {
                        println!(
                            "  {:>+8.2} ms ({:>+6.1}%)  {} ({})",
                            c.delta_ms, c.delta_pct, c.function, c.file
                        );
                    }
                }
            }
            Ok(ExitCode::SUCCESS)
        }
        "profile-diff" => {
            let mut positional: Vec<String> = Vec::new();
            let mut top: usize = 20;
            let mut min_delta_pp: f64 = 0.5;
            let mut inclusive = false;
            let mut format = ProfileDiffFormat::Text;
            let mut theme = SvgTheme::Dark;
            let mut out_path: Option<String> = None;
            let mut csv_out_path: Option<String> = None;

            let mut i = 0;
            let mut after_dd = false;
            while i < rest.len() {
                if after_dd {
                    positional.push(rest[i].clone());
                    i += 1;
                    continue;
                }
                if rest[i] == "--" {
                    after_dd = true;
                    i += 1;
                    continue;
                }
                let (flag, inline) = split_flag_arg(&rest[i]);
                match flag {
                    "-h" | "--help" => {
                        reject_bool_value(flag, inline)?;
                        print_subcommand_help(cmd);
                        return Ok(ExitCode::SUCCESS);
                    }
                    "--top" => {
                        let v = take_val(rest, &mut i, inline, "--top")?;
                        top = v
                            .parse()
                            .map_err(|_| format!("invalid --top value '{v}'"))?;
                    }
                    "--min-delta" => {
                        let v = take_val(rest, &mut i, inline, "--min-delta")?;
                        min_delta_pp = v
                            .parse()
                            .map_err(|_| format!("invalid --min-delta value '{v}'"))?;
                    }
                    "--inclusive" => {
                        reject_bool_value(flag, inline)?;
                        inclusive = true;
                    }
                    "--format" => {
                        let v = take_val(rest, &mut i, inline, "--format")?;
                        format = ProfileDiffFormat::parse_str(&v)?;
                    }
                    "--csv" => {
                        csv_out_path = Some(take_val(rest, &mut i, inline, "--csv")?);
                    }
                    "--theme" => {
                        let v = take_val(rest, &mut i, inline, "--theme")?;
                        theme = SvgTheme::parse_str(&v)?;
                    }
                    "-o" | "--out" => {
                        out_path = Some(take_val(rest, &mut i, inline, flag)?);
                    }
                    "--json" => {
                        reject_bool_value(flag, inline)?;
                        format = ProfileDiffFormat::Json;
                    }
                    other if other.starts_with('-') => {
                        return Err(format!("unknown option '{}' for profile-diff", rest[i]));
                    }
                    _ => positional.push(rest[i].clone()),
                }
                i += 1;
            }

            if positional.len() != 2 {
                return Err(
                    "profile-diff requires exactly two profile paths: oa profile-diff <BASE> <CAND> [OPTIONS]"
                        .to_string(),
                );
            }

            let rep = run_profile_diff(ProfileDiffParams {
                base_path: positional[0].clone(),
                cand_path: positional[1].clone(),
                top,
                min_delta_pp,
                inclusive,
            })?;

            if let Some(ref file) = csv_out_path {
                write_output_file(file, &render_profile_diff_csv(&rep), "profile-diff CSV")?;
            }

            let rendered = match format {
                ProfileDiffFormat::Text => render_profile_diff_text(&rep),
                ProfileDiffFormat::Json => {
                    let mut s = serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?;
                    s.push('\n');
                    s
                }
                ProfileDiffFormat::Markdown => render_profile_diff_markdown(&rep),
                ProfileDiffFormat::Csv => render_profile_diff_csv(&rep),
                ProfileDiffFormat::Html => render_profile_diff_html(&rep, theme),
            };

            if let Some(ref file) = out_path {
                if let Some(parent) = std::path::Path::new(file).parent() {
                    if !parent.as_os_str().is_empty() {
                        fs::create_dir_all(parent).map_err(|e| {
                            format!(
                                "failed to create directory '{}' for profile-diff output: {e}",
                                parent.display()
                            )
                        })?;
                    }
                }
                fs::write(file, &rendered)
                    .map_err(|e| format!("failed to write profile-diff report to '{file}': {e}"))?;
                println!("Wrote profile-diff report to {file}");
            } else {
                print!("{rendered}");
            }
            Ok(ExitCode::SUCCESS)
        }
        "evaluate" | "bench" => {
            let mut compare_against = None;
            let mut metric = None;
            let mut max_rss_regression = None;
            let mut max_wall_regression = None;
            let mut pairs = None;
            let mut warmup = None;
            let mut min_speedup = None;
            let mut alpha = None;
            let mut timeout_secs = None;
            let mut path = None;
            let mut as_json = false;

            let mut i = 0;
            while i < rest.len() {
                let (flag, inline) = split_flag_arg(&rest[i]);
                match flag {
                    "-h" | "--help" => {
                        reject_bool_value(flag, inline)?;
                        print_subcommand_help(cmd);
                        return Ok(ExitCode::SUCCESS);
                    }
                    "--against" => {
                        compare_against = Some(take_val(rest, &mut i, inline, "--against")?)
                    }
                    "--metric" => {
                        let v = take_val(rest, &mut i, inline, "--metric")?;
                        metric = Some(MetricTarget::parse_str(&v)?);
                    }
                    "--max-rss-regression" => {
                        let v = take_val(rest, &mut i, inline, "--max-rss-regression")?;
                        max_rss_regression =
                            Some(v.parse().map_err(|_| {
                                format!("invalid --max-rss-regression value '{v}'")
                            })?);
                    }
                    "--max-wall-regression" => {
                        let v = take_val(rest, &mut i, inline, "--max-wall-regression")?;
                        max_wall_regression =
                            Some(v.parse().map_err(|_| {
                                format!("invalid --max-wall-regression value '{v}'")
                            })?);
                    }
                    "--pairs" => {
                        let v = take_val(rest, &mut i, inline, "--pairs")?;
                        pairs = Some(
                            v.parse()
                                .map_err(|_| format!("invalid --pairs value '{v}'"))?,
                        );
                    }
                    "--warmup" => {
                        let v = take_val(rest, &mut i, inline, "--warmup")?;
                        warmup = Some(
                            v.parse()
                                .map_err(|_| format!("invalid --warmup value '{v}'"))?,
                        );
                    }
                    "--min-speedup" => {
                        let v = take_val(rest, &mut i, inline, "--min-speedup")?;
                        min_speedup = Some(
                            v.parse()
                                .map_err(|_| format!("invalid --min-speedup value '{v}'"))?,
                        );
                    }
                    "--alpha" => {
                        let v = take_val(rest, &mut i, inline, "--alpha")?;
                        alpha = Some(
                            v.parse()
                                .map_err(|_| format!("invalid --alpha value '{v}'"))?,
                        );
                    }
                    "--timeout" => {
                        let v = take_val(rest, &mut i, inline, "--timeout")?;
                        timeout_secs = Some(parse_timeout_secs(&v)?);
                    }
                    "--path" => path = Some(take_val(rest, &mut i, inline, "--path")?),
                    "--json" => {
                        reject_bool_value(flag, inline)?;
                        as_json = true;
                    }
                    _ => return Err(format!("unknown option '{}' for evaluate", rest[i])),
                }
                i += 1;
            }

            let _timeout_guard = ScopedCommandTimeout::from_secs(timeout_secs);
            let rec = evaluate_session(EvaluateParams {
                path,
                compare_against,
                metric,
                max_rss_regression,
                max_wall_regression,
                pairs,
                warmup,
                min_speedup,
                alpha,
            })?;

            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&rec).map_err(|e| e.to_string())?
                );
            } else {
                let unit = rec.metric.unit();
                println!(
                    "Verdict: {:?} (vs {}, metric {:?})",
                    rec.verdict, rec.compare_against, rec.metric
                );
                println!("Reason : {}", rec.reason);
                if let Some(ref eq) = rec.equivalence {
                    println!("Equiv  : {}", eq.details);
                }
                if let Some(ref st) = rec.stats {
                    println!(
                        "Ref    : {:.2} {unit} median (p95 {:.2} {unit}, MAD {:.2} {unit}, n={})",
                        st.baseline.median_ms,
                        st.baseline.p95_ms,
                        st.baseline.mad_ms,
                        st.baseline.count
                    );
                    println!(
                        "Cand   : {:.2} {unit} median (p95 {:.2} {unit}, MAD {:.2} {unit}, n={})",
                        st.candidate.median_ms,
                        st.candidate.p95_ms,
                        st.candidate.mad_ms,
                        st.candidate.count
                    );
                    println!(
                        "Gain   : {:.2}x paired (95% CI [{:.2}x, {:.2}x], Mann-Whitney p={:.4})",
                        st.paired_ratio_median, st.ci95_low, st.ci95_high, st.mann_whitney_p
                    );
                }
                if let (Some(r_rss), Some(c_rss)) =
                    (rec.reference_peak_rss_kb, rec.candidate_peak_rss_kb)
                {
                    let pct = if r_rss > 0 {
                        ((c_rss as f64 - r_rss as f64) / r_rss as f64) * 100.0
                    } else {
                        0.0
                    };
                    println!("PeakRSS: {r_rss} KiB -> {c_rss} KiB ({pct:+.1}%)");
                }
                if let Some(vs_base) = rec.speedup_vs_baseline {
                    println!("Cumul. : {:.2}x vs baseline", vs_base);
                }
                for w in &rec.warnings {
                    println!("Warning: {w}");
                }
            }
            if matches!(
                rec.verdict,
                EvalVerdict::CheatBlocked
                    | EvalVerdict::BuildFail
                    | EvalVerdict::TestsFail
                    | EvalVerdict::EquivalenceFail
            ) {
                return Ok(ExitCode::from(2));
            }
            Ok(ExitCode::SUCCESS)
        }
        "checkpoint" => {
            let mut action = None;
            let mut hypothesis = None;
            let mut dead_end = None;
            let mut force = false;
            let mut path = None;
            let mut as_json = false;

            let mut i = 0;
            while i < rest.len() {
                let (flag, inline) = split_flag_arg(&rest[i]);
                match flag {
                    "-h" | "--help" => {
                        reject_bool_value(flag, inline)?;
                        print_subcommand_help(cmd);
                        return Ok(ExitCode::SUCCESS);
                    }
                    "--keep" => {
                        reject_bool_value(flag, inline)?;
                        action = Some(CheckpointAction::Keep);
                    }
                    "--revert" => {
                        reject_bool_value(flag, inline)?;
                        action = Some(CheckpointAction::Revert);
                    }
                    "--hypothesis" => {
                        hypothesis = Some(take_val(rest, &mut i, inline, "--hypothesis")?)
                    }
                    "--dead-end" => dead_end = Some(take_val(rest, &mut i, inline, "--dead-end")?),
                    "--force" => {
                        reject_bool_value(flag, inline)?;
                        force = true;
                    }
                    "--path" => path = Some(take_val(rest, &mut i, inline, "--path")?),
                    "--json" => {
                        reject_bool_value(flag, inline)?;
                        as_json = true;
                    }
                    _ => return Err(format!("unknown option '{}' for checkpoint", rest[i])),
                }
                i += 1;
            }

            let action = action
                .ok_or_else(|| "checkpoint requires either --keep or --revert".to_string())?;
            let hypothesis =
                hypothesis.ok_or_else(|| "checkpoint requires --hypothesis <TEXT>".to_string())?;

            let res = checkpoint_session(CheckpointParams {
                path,
                action,
                hypothesis,
                dead_end,
                force,
            })?;

            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&res).map_err(|e| e.to_string())?
                );
            } else {
                println!("{}", res.message);
            }
            Ok(ExitCode::SUCCESS)
        }
        "ledger" => {
            let mut path = None;
            let mut format = LedgerFormat::Text;
            let mut decision = LedgerDecision::All;
            let mut pareto_only = false;
            let mut limit: Option<usize> = None;
            let mut csv_path: Option<String> = None;
            let mut out_path: Option<String> = None;
            let mut i = 0;
            while i < rest.len() {
                let (flag, inline) = split_flag_arg(&rest[i]);
                match flag {
                    "-h" | "--help" => {
                        reject_bool_value(flag, inline)?;
                        print_subcommand_help(cmd);
                        return Ok(ExitCode::SUCCESS);
                    }
                    "--path" => path = Some(take_val(rest, &mut i, inline, "--path")?),
                    "--format" => {
                        let v = take_val(rest, &mut i, inline, "--format")?;
                        format = LedgerFormat::parse_str(&v)?;
                    }
                    "--decision" => {
                        let v = take_val(rest, &mut i, inline, "--decision")?;
                        decision = LedgerDecision::parse_str(&v)?;
                    }
                    "--kept" => {
                        reject_bool_value(flag, inline)?;
                        decision = LedgerDecision::Kept;
                    }
                    "--reverted" => {
                        reject_bool_value(flag, inline)?;
                        decision = LedgerDecision::Reverted;
                    }
                    "--pareto" => {
                        reject_bool_value(flag, inline)?;
                        pareto_only = true;
                    }
                    "--limit" => {
                        let v = take_val(rest, &mut i, inline, "--limit")?;
                        let n: usize = v
                            .parse()
                            .map_err(|_| format!("invalid --limit value '{v}'"))?;
                        if n == 0 {
                            return Err("--limit must be at least 1".to_string());
                        }
                        limit = Some(n);
                    }
                    "--csv" => csv_path = Some(take_val(rest, &mut i, inline, "--csv")?),
                    "-o" | "--out" => out_path = Some(take_val(rest, &mut i, inline, flag)?),
                    "--json" => {
                        reject_bool_value(flag, inline)?;
                        format = LedgerFormat::Json;
                    }
                    _ => return Err(format!("unknown option '{}' for ledger", rest[i])),
                }
                i += 1;
            }
            let raw = get_ledger(path.as_deref())?;
            let filtered = filter_ledger_response(
                &raw,
                &LedgerQuery {
                    decision,
                    pareto_only,
                    limit,
                },
            );
            if let Some(ref file) = csv_path {
                let csv = render_ledger_csv(&filtered);
                write_output_file(file, &csv, "ledger CSV")?;
            }
            let rendered = match format {
                LedgerFormat::Text => {
                    let mut text = render_ledger_text(&filtered);
                    if let Some(ref file) = csv_path {
                        text.push_str(&format!("CSV     : {file}\n"));
                    }
                    text
                }
                LedgerFormat::Json => {
                    let mut j =
                        serde_json::to_string_pretty(&filtered).map_err(|e| e.to_string())?;
                    j.push('\n');
                    j
                }
                LedgerFormat::Markdown => render_ledger_markdown(&filtered),
                LedgerFormat::Csv => render_ledger_csv(&filtered),
            };
            if let Some(ref file) = out_path {
                write_output_file(file, &rendered, "ledger")?;
                println!("Wrote ledger to {file}");
            } else {
                let stdout = io::stdout();
                let mut out = BufWriter::with_capacity(64 * 1024, stdout.lock());
                out.write_all(rendered.as_bytes())
                    .map_err(|e| e.to_string())?;
                out.flush().map_err(|e| e.to_string())?;
            }
            Ok(ExitCode::SUCCESS)
        }
        "report" => {
            let mut format = "md".to_string();
            let mut theme = SvgTheme::Dark;
            let mut out_path = None;
            let mut path = None;
            let mut i = 0;
            while i < rest.len() {
                let (flag, inline) = split_flag_arg(&rest[i]);
                match flag {
                    "-h" | "--help" => {
                        reject_bool_value(flag, inline)?;
                        print_subcommand_help(cmd);
                        return Ok(ExitCode::SUCCESS);
                    }
                    "--format" => format = take_val(rest, &mut i, inline, "--format")?,
                    "--theme" => {
                        let v = take_val(rest, &mut i, inline, "--theme")?;
                        theme = SvgTheme::parse_str(&v)?;
                    }
                    "--svg" => {
                        format = "svg".to_string();
                        out_path = Some(take_val(rest, &mut i, inline, "--svg")?);
                    }
                    "--html" => {
                        format = "html".to_string();
                        out_path = Some(take_val(rest, &mut i, inline, "--html")?);
                    }
                    "--csv" => {
                        format = "csv".to_string();
                        out_path = Some(take_val(rest, &mut i, inline, "--csv")?);
                    }
                    "--sarif" => {
                        format = "sarif".to_string();
                        out_path = Some(take_val(rest, &mut i, inline, "--sarif")?);
                    }
                    "--junit" => {
                        format = "junit".to_string();
                        out_path = Some(take_val(rest, &mut i, inline, "--junit")?);
                    }
                    "-o" | "--out" => out_path = Some(take_val(rest, &mut i, inline, flag)?),
                    "--path" => path = Some(take_val(rest, &mut i, inline, "--path")?),
                    _ => return Err(format!("unknown option '{}' for report", rest[i])),
                }
                i += 1;
            }

            if format.eq_ignore_ascii_case("json") {
                let res = get_ledger(path.as_deref())?;
                if let Some(file) = out_path {
                    let f = File::create(&file)
                        .map_err(|e| format!("failed to write report to '{file}': {e}"))?;
                    let mut w = BufWriter::with_capacity(64 * 1024, f);
                    serde_json::to_writer_pretty(&mut w, &res)
                        .map_err(|e| format!("failed to write report to '{file}': {e}"))?;
                    w.flush()
                        .map_err(|e| format!("failed to write report to '{file}': {e}"))?;
                    println!("Wrote report to {file}");
                } else {
                    let stdout = io::stdout();
                    let mut out = BufWriter::with_capacity(64 * 1024, stdout.lock());
                    serde_json::to_writer_pretty(&mut out, &res).map_err(|e| e.to_string())?;
                    out.flush().map_err(|e| e.to_string())?;
                }
                return Ok(ExitCode::SUCCESS);
            }

            let content = match format.to_ascii_lowercase().as_str() {
                "svg" => render_svg_report(path.as_deref(), theme)?,
                "html" => render_html_report(path.as_deref(), theme)?,
                "csv" => render_csv_report(path.as_deref())?,
                "sarif" => render_sarif_report(path.as_deref())?,
                "junit" => render_junit_report(path.as_deref())?,
                "md" | "markdown" => render_markdown_report(path.as_deref())?,
                _ => {
                    return Err(format!(
                        "invalid --format '{format}' for report: expected md, markdown, json, svg, html, csv, sarif, or junit"
                    ));
                }
            };

            if let Some(file) = out_path {
                write_output_file(&file, &content, "report")?;
                println!("Wrote report to {file}");
            } else {
                print!("{content}");
            }
            Ok(ExitCode::SUCCESS)
        }
        "diff" => {
            let mut out_path = None;
            let mut stat_only = false;
            let mut path = None;
            let mut as_json = false;
            let mut format = None;
            let mut i = 0;
            while i < rest.len() {
                let (flag, inline) = split_flag_arg(&rest[i]);
                match flag {
                    "-h" | "--help" => {
                        reject_bool_value(flag, inline)?;
                        print_subcommand_help(cmd);
                        return Ok(ExitCode::SUCCESS);
                    }
                    "--out" | "--patch" => out_path = Some(take_val(rest, &mut i, inline, flag)?),
                    "--stat" => {
                        reject_bool_value(flag, inline)?;
                        stat_only = true;
                    }
                    "--path" => path = Some(take_val(rest, &mut i, inline, "--path")?),
                    "--json" => {
                        reject_bool_value(flag, inline)?;
                        as_json = true;
                    }
                    "--format" => format = Some(take_val(rest, &mut i, inline, "--format")?),
                    _ => return Err(format!("unknown option '{}' for diff", rest[i])),
                }
                i += 1;
            }
            if let Some(ref fmt) = format {
                match fmt.to_ascii_lowercase().as_str() {
                    "patch" => {
                        as_json = false;
                        stat_only = false;
                    }
                    "json" => {
                        as_json = true;
                        stat_only = false;
                    }
                    "stat" => {
                        stat_only = true;
                        as_json = false;
                    }
                    _ => {
                        return Err(format!(
                            "invalid --format '{fmt}' for diff: expected patch, json, or stat"
                        ));
                    }
                }
            }
            let rep = export_diff(path.as_deref())?;
            if let Some(file) = out_path {
                let body = if as_json {
                    serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?
                } else if stat_only {
                    rep.diff_stat.clone()
                } else {
                    rep.patch.clone()
                };
                fs::write(&file, &body)
                    .map_err(|e| format!("failed to write patch to '{file}': {e}"))?;
                println!(
                    "Wrote patch ({} file(s), {} bytes) to {file}",
                    rep.changed_files.len(),
                    body.len()
                );
            } else if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?
                );
            } else if stat_only {
                println!("{}", rep.diff_stat);
            } else {
                print!("{}", rep.patch);
            }
            Ok(ExitCode::SUCCESS)
        }
        "clean" => {
            let mut delete_refs = false;
            let mut path = None;
            let mut as_json = false;
            let mut i = 0;
            while i < rest.len() {
                let (flag, inline) = split_flag_arg(&rest[i]);
                match flag {
                    "-h" | "--help" => {
                        reject_bool_value(flag, inline)?;
                        print_subcommand_help(cmd);
                        return Ok(ExitCode::SUCCESS);
                    }
                    "--refs" => {
                        reject_bool_value(flag, inline)?;
                        delete_refs = true;
                    }
                    "--path" => path = Some(take_val(rest, &mut i, inline, "--path")?),
                    "--json" => {
                        reject_bool_value(flag, inline)?;
                        as_json = true;
                    }
                    _ => return Err(format!("unknown option '{}' for clean", rest[i])),
                }
                i += 1;
            }
            let rep = clean_session(path.as_deref(), delete_refs)?;
            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?
                );
            } else {
                println!("Cleaned oa session in {}", rep.repo_root);
                println!(
                    "  Worktrees removed : {}",
                    if rep.removed_worktrees.is_empty() {
                        "none".to_string()
                    } else {
                        rep.removed_worktrees.join(", ")
                    }
                );
                println!("  .oa/ removed      : {}", rep.removed_oa_dir);
                if delete_refs {
                    println!(
                        "  Refs deleted      : {}",
                        if rep.deleted_refs.is_empty() {
                            "none".to_string()
                        } else {
                            rep.deleted_refs.join(", ")
                        }
                    );
                }
            }
            Ok(ExitCode::SUCCESS)
        }
        "verify" => {
            let mut metric = None;
            let mut max_rss_regression = None;
            let mut max_wall_regression = None;
            let mut pairs = None;
            let mut warmup = None;
            let mut min_speedup = None;
            let mut alpha = None;
            let mut timeout_secs = None;
            let mut path = None;
            let mut format = VerifyFormat::Text;
            let mut no_footer = false;
            let mut out_path: Option<String> = None;
            let mut csv_out_path: Option<String> = None;
            let mut sarif_out_path: Option<String> = None;
            let mut junit_out_path: Option<String> = None;

            let mut i = 0;
            while i < rest.len() {
                let (flag, inline) = split_flag_arg(&rest[i]);
                match flag {
                    "-h" | "--help" => {
                        reject_bool_value(flag, inline)?;
                        print_subcommand_help(cmd);
                        return Ok(ExitCode::SUCCESS);
                    }
                    "--metric" => {
                        let v = take_val(rest, &mut i, inline, "--metric")?;
                        metric = Some(MetricTarget::parse_str(&v)?);
                    }
                    "--max-rss-regression" => {
                        let v = take_val(rest, &mut i, inline, "--max-rss-regression")?;
                        max_rss_regression =
                            Some(v.parse().map_err(|_| {
                                format!("invalid --max-rss-regression value '{v}'")
                            })?);
                    }
                    "--max-wall-regression" => {
                        let v = take_val(rest, &mut i, inline, "--max-wall-regression")?;
                        max_wall_regression =
                            Some(v.parse().map_err(|_| {
                                format!("invalid --max-wall-regression value '{v}'")
                            })?);
                    }
                    "--pairs" => {
                        let v = take_val(rest, &mut i, inline, "--pairs")?;
                        pairs = Some(
                            v.parse()
                                .map_err(|_| format!("invalid --pairs value '{v}'"))?,
                        );
                    }
                    "--warmup" => {
                        let v = take_val(rest, &mut i, inline, "--warmup")?;
                        warmup = Some(
                            v.parse()
                                .map_err(|_| format!("invalid --warmup value '{v}'"))?,
                        );
                    }
                    "--min-speedup" => {
                        let v = take_val(rest, &mut i, inline, "--min-speedup")?;
                        min_speedup = Some(
                            v.parse()
                                .map_err(|_| format!("invalid --min-speedup value '{v}'"))?,
                        );
                    }
                    "--alpha" => {
                        let v = take_val(rest, &mut i, inline, "--alpha")?;
                        alpha = Some(
                            v.parse()
                                .map_err(|_| format!("invalid --alpha value '{v}'"))?,
                        );
                    }
                    "--timeout" => {
                        let v = take_val(rest, &mut i, inline, "--timeout")?;
                        timeout_secs = Some(parse_timeout_secs(&v)?);
                    }
                    "--format" => {
                        let v = take_val(rest, &mut i, inline, "--format")?;
                        format = VerifyFormat::parse_str(&v)?;
                    }
                    "--markdown" | "--md" => {
                        reject_bool_value(flag, inline)?;
                        format = VerifyFormat::Markdown;
                    }
                    "--no-footer" => {
                        reject_bool_value(flag, inline)?;
                        no_footer = true;
                    }
                    "--csv" => csv_out_path = Some(take_val(rest, &mut i, inline, "--csv")?),
                    "--sarif" => sarif_out_path = Some(take_val(rest, &mut i, inline, "--sarif")?),
                    "--junit" => junit_out_path = Some(take_val(rest, &mut i, inline, "--junit")?),
                    "-o" | "--out" => out_path = Some(take_val(rest, &mut i, inline, flag)?),
                    "--path" => path = Some(take_val(rest, &mut i, inline, "--path")?),
                    "--json" => {
                        reject_bool_value(flag, inline)?;
                        format = VerifyFormat::Json;
                    }
                    _ => return Err(format!("unknown option '{}' for verify", rest[i])),
                }
                i += 1;
            }

            let _timeout_guard = ScopedCommandTimeout::from_secs(timeout_secs);
            let rep = verify_session(VerifyParams {
                path,
                metric,
                max_rss_regression,
                max_wall_regression,
                pairs,
                warmup,
                min_speedup,
                alpha,
            })?;

            if let Some(ref file) = csv_out_path {
                write_output_file(file, &render_verify_csv(&rep), "verify CSV report")?;
            }
            if let Some(ref file) = sarif_out_path {
                write_output_file(file, &render_verify_sarif(&rep), "verify SARIF report")?;
            }
            if let Some(ref file) = junit_out_path {
                write_output_file(file, &render_verify_junit(&rep), "verify JUnit report")?;
            }

            let rendered = match format {
                VerifyFormat::Text => {
                    let mut text = render_verify_text(&rep);
                    if let Some(ref file) = csv_out_path {
                        text.push_str(&format!("CSV    : {file}\n"));
                    }
                    if let Some(ref file) = sarif_out_path {
                        text.push_str(&format!("SARIF  : {file}\n"));
                    }
                    if let Some(ref file) = junit_out_path {
                        text.push_str(&format!("JUnit  : {file}\n"));
                    }
                    text
                }
                VerifyFormat::Json => format!(
                    "{}\n",
                    serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?
                ),
                VerifyFormat::Markdown => render_verify_markdown_with_footer(&rep, !no_footer),
                VerifyFormat::Csv => render_verify_csv(&rep),
                VerifyFormat::Sarif => render_verify_sarif(&rep),
                VerifyFormat::Junit => render_verify_junit(&rep),
            };

            if let Some(ref file) = out_path {
                write_output_file(file, &rendered, "verify report")?;
                println!("Wrote verify report to {file}");
            } else {
                print!("{rendered}");
            }
            if rep.passed {
                Ok(ExitCode::SUCCESS)
            } else {
                Ok(ExitCode::from(2))
            }
        }
        "status" => {
            let mut path = None;
            let mut as_json = false;
            let mut i = 0;
            while i < rest.len() {
                let (flag, inline) = split_flag_arg(&rest[i]);
                match flag {
                    "-h" | "--help" => {
                        reject_bool_value(flag, inline)?;
                        print_subcommand_help(cmd);
                        return Ok(ExitCode::SUCCESS);
                    }
                    "--path" => path = Some(take_val(rest, &mut i, inline, "--path")?),
                    "--json" => {
                        reject_bool_value(flag, inline)?;
                        as_json = true;
                    }
                    _ => return Err(format!("unknown option '{}' for status", rest[i])),
                }
                i += 1;
            }
            let st = session_status(path.as_deref())?;
            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&st).map_err(|e| e.to_string())?
                );
            } else {
                println!("oa session: {}", st.repo_root);
                println!("  Metric    : {:?}", st.metric);
                println!(
                    "  Commits   : {} -> {}",
                    hash_prefix(&st.baseline_commit, 10),
                    hash_prefix(&st.best_commit, 10)
                );
                println!(
                    "  Wall time : {:.2} ms -> {:.2} ms",
                    st.baseline_median_ms, st.best_median_ms
                );
                if let (Some(b_rss), Some(best_rss)) =
                    (st.baseline_peak_rss_kb, st.best_peak_rss_kb)
                {
                    let pct = if b_rss > 0 {
                        ((best_rss as f64 - b_rss as f64) / b_rss as f64) * 100.0
                    } else {
                        0.0
                    };
                    println!("  Peak RSS  : {b_rss} KiB -> {best_rss} KiB ({pct:+.1}%)");
                }
                println!(
                    "  Gain      : {:.2}x cumulative ({} kept, {} reverted, Pareto {:?})",
                    st.cumulative_gain, st.kept_count, st.reverted_count, st.pareto_frontier_ids
                );
                println!(
                    "  Locks     : {} file(s) ({})",
                    st.locked_files_count,
                    if st.cheat_guard_ok { "OK" } else { "VIOLATION" }
                );
                for v in &st.cheat_violations {
                    println!("    ! {v}");
                }
                if !st.modified_vs_best.is_empty() {
                    println!("  Dirty     : {}", st.modified_vs_best.join(", "));
                }
                if !st.diff_stat_vs_baseline.trim().is_empty() {
                    println!("  Diff vs baseline:");
                    for line in st.diff_stat_vs_baseline.lines() {
                        println!("    {line}");
                    }
                }
            }
            Ok(ExitCode::SUCCESS)
        }
        "compare" => {
            let mut positional = Vec::new();
            let mut saw_double_dash = false;
            let mut cmd_a_flag = None;
            let mut cmd_b_flag = None;
            let mut git_spec = None;
            let mut git_refs_spec = None;
            let mut save_snapshot_path = None;
            let mut baseline_snapshot_path = None;
            let mut label_flag = None;
            let mut bench_cmd = None;
            let mut build_cmd = None;
            let mut prepare_cmd = None;
            let mut cleanup_cmd = None;
            let mut copy_files = Vec::new();
            let mut env_vars = Vec::new();
            let mut metric = MetricTarget::Wall;
            let mut max_rss_regression = None;
            let mut max_wall_regression = None;
            let mut pairs = 10usize;
            let mut warmup = 2usize;
            let mut min_speedup = 1.03;
            let mut alpha = 0.01;
            let mut pin_core = None;
            let mut timeout_secs = None;
            let mut check_output = false;
            let mut heap_track = false;
            let mut fail_on_regression = false;
            let mut force_matrix = false;
            let mut format = CompareFormat::Text;
            let mut no_footer = false;
            let mut out_path = None;
            let mut svg_path = None;
            let mut diff_svg_path = None;
            let mut html_path = None;
            let mut theme = SvgTheme::Dark;
            let mut csv_path = None;
            let mut summary_csv_path = None;
            let mut sarif_path = None;
            let mut junit_path = None;
            let mut path = None;

            let mut i = 0;
            while i < rest.len() {
                let (flag, inline) = split_flag_arg(&rest[i]);
                match flag {
                    "-h" | "--help" => {
                        reject_bool_value(flag, inline)?;
                        print_subcommand_help(cmd);
                        return Ok(ExitCode::SUCCESS);
                    }
                    "--" => {
                        saw_double_dash = true;
                        positional.extend(rest[i + 1..].iter().cloned());
                        break;
                    }
                    "-a" | "--a" | "--cmd-a" => {
                        cmd_a_flag = Some(take_val(rest, &mut i, inline, "--cmd-a")?)
                    }
                    "-b" | "--b" | "--cmd-b" => {
                        cmd_b_flag = Some(take_val(rest, &mut i, inline, "--cmd-b")?)
                    }
                    "--matrix" => {
                        reject_bool_value(flag, inline)?;
                        force_matrix = true;
                    }
                    "--git" => git_spec = Some(take_val(rest, &mut i, inline, "--git")?),
                    "--git-refs" => {
                        git_refs_spec = Some(take_val(rest, &mut i, inline, "--git-refs")?)
                    }
                    "--save-snapshot" => {
                        save_snapshot_path =
                            Some(take_val(rest, &mut i, inline, "--save-snapshot")?)
                    }
                    "--baseline-snapshot" => {
                        baseline_snapshot_path =
                            Some(take_val(rest, &mut i, inline, "--baseline-snapshot")?)
                    }
                    "--label" => label_flag = Some(take_val(rest, &mut i, inline, "--label")?),
                    "--bench" => bench_cmd = Some(take_val(rest, &mut i, inline, "--bench")?),
                    "--build" => build_cmd = Some(take_val(rest, &mut i, inline, "--build")?),
                    "--prepare" => {
                        let v = take_val(rest, &mut i, inline, "--prepare")?;
                        prepare_cmd = Some(normalize_prepare_cmd(&v)?);
                    }
                    "--cleanup" => {
                        let v = take_val(rest, &mut i, inline, "--cleanup")?;
                        cleanup_cmd = Some(normalize_cleanup_cmd(&v)?);
                    }
                    "--copy" => copy_files.push(take_val(rest, &mut i, inline, "--copy")?),
                    "--env" => {
                        let v = take_val(rest, &mut i, inline, "--env")?;
                        env_vars.push(parse_env_pair(&v)?);
                    }
                    "--metric" => {
                        let v = take_val(rest, &mut i, inline, "--metric")?;
                        metric = MetricTarget::parse_str(&v)?;
                    }
                    "--max-rss-regression" => {
                        let v = take_val(rest, &mut i, inline, "--max-rss-regression")?;
                        max_rss_regression =
                            Some(v.parse().map_err(|_| {
                                format!("invalid --max-rss-regression value '{v}'")
                            })?);
                    }
                    "--max-wall-regression" => {
                        let v = take_val(rest, &mut i, inline, "--max-wall-regression")?;
                        max_wall_regression =
                            Some(v.parse().map_err(|_| {
                                format!("invalid --max-wall-regression value '{v}'")
                            })?);
                    }
                    "--pairs" => {
                        let v = take_val(rest, &mut i, inline, "--pairs")?;
                        pairs = v
                            .parse()
                            .map_err(|_| format!("invalid --pairs value '{v}'"))?;
                    }
                    "--warmup" => {
                        let v = take_val(rest, &mut i, inline, "--warmup")?;
                        warmup = v
                            .parse()
                            .map_err(|_| format!("invalid --warmup value '{v}'"))?;
                    }
                    "--min-speedup" => {
                        let v = take_val(rest, &mut i, inline, "--min-speedup")?;
                        min_speedup = v
                            .parse()
                            .map_err(|_| format!("invalid --min-speedup value '{v}'"))?;
                    }
                    "--alpha" => {
                        let v = take_val(rest, &mut i, inline, "--alpha")?;
                        alpha = v
                            .parse()
                            .map_err(|_| format!("invalid --alpha value '{v}'"))?;
                    }
                    "--pin-core" => {
                        let v = take_val(rest, &mut i, inline, "--pin-core")?;
                        pin_core = Some(
                            v.parse()
                                .map_err(|_| format!("invalid --pin-core value '{v}'"))?,
                        );
                    }
                    "--timeout" => {
                        let v = take_val(rest, &mut i, inline, "--timeout")?;
                        timeout_secs = Some(parse_timeout_secs(&v)?);
                    }
                    "--check-output" => {
                        reject_bool_value(flag, inline)?;
                        check_output = true;
                    }
                    "--heap-track" => {
                        reject_bool_value(flag, inline)?;
                        heap_track = true;
                    }
                    "--fail-on-regression" => {
                        reject_bool_value(flag, inline)?;
                        fail_on_regression = true;
                    }
                    "--markdown" | "--md" => {
                        reject_bool_value(flag, inline)?;
                        format = CompareFormat::Markdown;
                    }
                    "--format" => {
                        let v = take_val(rest, &mut i, inline, "--format")?;
                        format = CompareFormat::parse_str(&v)?;
                    }
                    "-o" | "--out" => {
                        out_path = Some(take_val(rest, &mut i, inline, flag)?);
                    }
                    "--no-footer" => {
                        reject_bool_value(flag, inline)?;
                        no_footer = true;
                    }
                    "--svg" => svg_path = Some(take_val(rest, &mut i, inline, "--svg")?),
                    "--diff-svg" => {
                        diff_svg_path = Some(take_val(rest, &mut i, inline, "--diff-svg")?)
                    }
                    "--html" => html_path = Some(take_val(rest, &mut i, inline, "--html")?),
                    "--theme" => {
                        let v = take_val(rest, &mut i, inline, "--theme")?;
                        theme = SvgTheme::parse_str(&v)?;
                    }
                    "--csv" => csv_path = Some(take_val(rest, &mut i, inline, "--csv")?),
                    "--summary-csv" => {
                        summary_csv_path = Some(take_val(rest, &mut i, inline, "--summary-csv")?)
                    }
                    "--sarif" => sarif_path = Some(take_val(rest, &mut i, inline, "--sarif")?),
                    "--junit" => junit_path = Some(take_val(rest, &mut i, inline, "--junit")?),
                    "--path" => path = Some(take_val(rest, &mut i, inline, "--path")?),
                    "--json" => {
                        reject_bool_value(flag, inline)?;
                        format = CompareFormat::Json;
                    }
                    other if other.starts_with('-') => {
                        return Err(format!("unknown option '{}' for compare", rest[i]));
                    }
                    pos => positional.push(pos.to_string()),
                }
                i += 1;
            }
            let _timeout_guard = ScopedCommandTimeout::from_secs(timeout_secs);
            if git_spec.is_some() && git_refs_spec.is_some() {
                return Err("cannot combine --git and --git-refs".to_string());
            }
            if (git_spec.is_some() || git_refs_spec.is_some())
                && (cmd_a_flag.is_some() || cmd_b_flag.is_some())
            {
                return Err("cannot combine --git/--git-refs with --cmd-a/--cmd-b".to_string());
            }
            if baseline_snapshot_path.is_some()
                && (git_spec.is_some() || git_refs_spec.is_some() || cmd_a_flag.is_some())
            {
                return Err(
                    "cannot combine --baseline-snapshot with --git, --git-refs, or --cmd-a"
                        .to_string(),
                );
            }
            if baseline_snapshot_path.is_some() && (heap_track || diff_svg_path.is_some()) {
                return Err(
                    "--heap-track / --diff-svg requires live baseline and candidate commands (not supported with --baseline-snapshot)"
                        .to_string(),
                );
            }

            // Single-command baseline snapshot capture mode:
            //   oa compare --save-snapshot main.json -- <CMD>
            //   oa compare --save-snapshot main.json "<CMD>"
            //   oa compare --save-snapshot main.json --bench "<CMD>"
            let is_single_snapshot_capture = !force_matrix
                && save_snapshot_path.is_some()
                && baseline_snapshot_path.is_none()
                && git_spec.is_none()
                && git_refs_spec.is_none()
                && cmd_b_flag.is_none()
                && (cmd_a_flag.is_some()
                    || bench_cmd.is_some()
                    || positional.len() == 1
                    || (saw_double_dash && !positional.is_empty()));

            if is_single_snapshot_capture {
                if matches!(
                    format,
                    CompareFormat::Csv | CompareFormat::Sarif | CompareFormat::Junit
                ) || summary_csv_path.is_some()
                    || sarif_path.is_some()
                    || junit_path.is_some()
                {
                    return Err(
                        "--format csv/sarif/junit and --summary-csv/--sarif/--junit require a comparison, not single-command --save-snapshot capture"
                            .to_string(),
                    );
                }
                let target_file = save_snapshot_path.as_deref().unwrap_or_default();
                let single_cmd = cmd_a_flag
                    .or(bench_cmd)
                    .or_else(|| (!positional.is_empty()).then(|| shell_join_tokens(&positional)))
                    .ok_or_else(|| {
                        "compare --save-snapshot requires a command (e.g. oa compare --save-snapshot main.json -- \"python3 bench.py\")"
                            .to_string()
                    })?;
                let require_rss = metric == MetricTarget::Rss || metric == MetricTarget::Pareto;
                let snap = capture_snapshot(CaptureSnapshotParams {
                    path,
                    cmd: single_cmd,
                    prepare_cmd,
                    cleanup_cmd,
                    label: label_flag,
                    env_vars,
                    pairs,
                    warmup,
                    pin_core,
                    require_rss,
                })?;
                save_snapshot(std::path::Path::new(target_file), &snap)?;
                if format == CompareFormat::Json {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&snap).map_err(|e| e.to_string())?
                    );
                } else if format == CompareFormat::Markdown {
                    let rss = snap
                        .peak_rss_median_kib
                        .map(|kb| format!("{kb} KiB"))
                        .unwrap_or_else(|| "n/a".to_string());
                    println!(
                        "| Label | Median (ms) | p95 (ms) | IQR (ms) | Peak RSS | Samples | Snapshot |\n\
                         | --- | ---: | ---: | ---: | ---: | ---: | --- |\n\
                         | `{}` | {:.2} | {:.2} | {:.2} | {} | {} | `{}` |",
                        snap.label,
                        snap.wall_summary.median_ms,
                        snap.wall_summary.p95_ms,
                        snap.wall_summary.iqr_ms,
                        rss,
                        snap.wall_ms.len(),
                        target_file
                    );
                } else {
                    println!("Snapshot: {target_file} (schema v{})", snap.schema_version);
                    println!("Label   : {}", snap.label);
                    println!("Command : {}", snap.command);
                    println!(
                        "Wall    : {:.2} ms median (p95 {:.2} ms, MAD {:.2} ms, n={})",
                        snap.wall_summary.median_ms,
                        snap.wall_summary.p95_ms,
                        snap.wall_summary.mad_ms,
                        snap.wall_ms.len()
                    );
                    if let Some(kb) = snap.peak_rss_median_kib {
                        println!("PeakRSS : {kb} KiB median (n={})", snap.peak_rss_kib.len());
                    }
                    if let Some(ref sha) = snap.stdout_sha256 {
                        println!("SHA-256 : {}..", hash_prefix(sha, 16));
                    }
                }
                return Ok(ExitCode::SUCCESS);
            }

            let is_matrix_mode = force_matrix
                || git_refs_spec.is_some()
                || (git_spec.is_none()
                    && baseline_snapshot_path.is_none()
                    && cmd_a_flag.is_none()
                    && cmd_b_flag.is_none()
                    && positional.len() >= 3);

            if is_matrix_mode {
                if force_matrix
                    && (git_spec.is_some()
                        || baseline_snapshot_path.is_some()
                        || cmd_a_flag.is_some()
                        || cmd_b_flag.is_some())
                {
                    return Err(
                        "--matrix cannot be combined with --git, --baseline-snapshot, --cmd-a, or --cmd-b"
                            .to_string(),
                    );
                }
                if save_snapshot_path.is_some() {
                    return Err(
                        "--save-snapshot is supported for single-command capture and 2-way comparisons, not matrix mode"
                            .to_string(),
                    );
                }
                if diff_svg_path.is_some() {
                    return Err(
                        "--diff-svg is only supported for 2-way comparisons (use --svg or --html for matrix mode)"
                            .to_string(),
                    );
                }
                let res = if let Some(refs_raw) = git_refs_spec {
                    let git_refs: Vec<String> = refs_raw
                        .split(',')
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToString::to_string)
                        .collect();
                    if git_refs.len() < 2 {
                        return Err(format!(
                            "invalid --git-refs '{refs_raw}': expected at least 2 comma-separated git revisions (e.g. --git-refs v1,v2,HEAD)"
                        ));
                    }
                    if bench_cmd.is_some() && !positional.is_empty() {
                        return Err(format!(
                            "unexpected positional argument '{}' when --bench is already set",
                            positional[0]
                        ));
                    }
                    let bcmd = bench_cmd
                        .or_else(|| (positional.len() == 1).then(|| positional[0].clone()))
                        .ok_or_else(|| {
                            "compare --git-refs requires --bench <CMD> (e.g. oa compare --git-refs v1,v2,HEAD --bench \"python3 bench.py\")"
                                .to_string()
                        })?;
                    compare_git_matrix(CompareGitMatrixParams {
                        path,
                        git_refs,
                        bench_cmd: bcmd,
                        build_cmd,
                        prepare_cmd,
                        cleanup_cmd,
                        copy_files,
                        env_vars,
                        metric,
                        max_rss_regression,
                        max_wall_regression,
                        pairs,
                        warmup,
                        min_speedup,
                        alpha,
                        pin_core,
                        check_output,
                    })?
                } else {
                    if positional.len() < 2 {
                        return Err(
                            "compare --matrix requires at least 2 commands (or --git-refs <R1,R2,...> --bench <CMD>)"
                                .to_string(),
                        );
                    }
                    compare_matrix(CompareMatrixParams {
                        path,
                        commands: positional,
                        prepare_cmd,
                        cleanup_cmd,
                        env_vars,
                        metric,
                        max_rss_regression,
                        max_wall_regression,
                        pairs,
                        warmup,
                        min_speedup,
                        alpha,
                        pin_core,
                        check_output,
                    })?
                };

                if let Some(ref file) = svg_path {
                    let svg = render_matrix_svg(&res, theme);
                    write_output_file(file, &svg, "SVG chart")?;
                }
                if let Some(ref file) = html_path {
                    let html = render_matrix_html(&res, theme);
                    write_output_file(file, &html, "HTML report")?;
                }
                if let Some(ref file) = csv_path {
                    let csv = render_matrix_csv(&res);
                    write_output_file(file, &csv, "CSV samples")?;
                }
                if let Some(ref file) = summary_csv_path {
                    let csv = render_matrix_summary_csv(&res);
                    write_output_file(file, &csv, "matrix summary CSV")?;
                }
                if let Some(ref file) = sarif_path {
                    let sarif = render_matrix_sarif(&res);
                    write_output_file(file, &sarif, "SARIF report")?;
                }
                if let Some(ref file) = junit_path {
                    let junit = render_matrix_junit(&res);
                    write_output_file(file, &junit, "JUnit XML report")?;
                }

                let primary_rendered = match format {
                    CompareFormat::Json => Some(format!(
                        "{}\n",
                        serde_json::to_string_pretty(&res).map_err(|e| e.to_string())?
                    )),
                    CompareFormat::Markdown => {
                        Some(render_matrix_markdown_with_footer(&res, !no_footer))
                    }
                    CompareFormat::Csv => Some(render_matrix_summary_csv(&res)),
                    CompareFormat::Sarif => Some(render_matrix_sarif(&res)),
                    CompareFormat::Junit => Some(render_matrix_junit(&res)),
                    CompareFormat::Text => None,
                };
                if let Some(body) = primary_rendered {
                    if let Some(ref file) = out_path {
                        write_output_file(file, &body, "compare report")?;
                        println!("Wrote compare report to {file}");
                    } else {
                        print!("{body}");
                    }
                } else {
                    let unit = res.metric.unit();
                    println!(
                        "Matrix  : {} candidates, n={} round-robin rounds (metric {:?})",
                        res.candidates.len(),
                        res.rounds,
                        res.metric
                    );
                    if let Some(ref bcmd) = res.bench_cmd {
                        println!("Bench   : {bcmd}");
                    }
                    println!("Fastest : {}", res.fastest_label);
                    for c in &res.candidates {
                        let rss_part = match (c.peak_rss_kb, c.rss_delta_pct, c.is_baseline) {
                            (Some(kb), _, true) => format!(" | RSS {kb} KiB"),
                            (Some(kb), Some(pct), false) => {
                                format!(" | RSS {kb} KiB ({pct:+.1}%)")
                            }
                            (Some(kb), None, false) => format!(" | RSS {kb} KiB"),
                            _ => String::new(),
                        };
                        if c.is_baseline {
                            println!(
                                "  #{:<2} {:>8.2} {unit}  baseline (1.00x){rss_part}  [{}]",
                                c.rank, c.summary.median_ms, c.label
                            );
                        } else {
                            let eq = if c.matches_baseline_output {
                                "eq"
                            } else {
                                "DIFF"
                            };
                            println!(
                                "  #{:<2} {:>8.2} {unit}  {:>5.2}x (95% CI [{:.2}x, {:.2}x], p={:.4}, {:?}, {eq}){rss_part}  [{}]",
                                c.rank,
                                c.summary.median_ms,
                                c.speedup_vs_baseline,
                                c.ci95_low,
                                c.ci95_high,
                                c.mann_whitney_p,
                                c.verdict,
                                c.label
                            );
                        }
                    }
                    println!(
                        "Output  : {} (baseline SHA-256 {}..)",
                        if res.all_outputs_identical {
                            "all identical SHA-256"
                        } else {
                            "differs"
                        },
                        hash_prefix(&res.baseline_stdout_sha256, 16)
                    );
                    if let Some(ref file) = svg_path {
                        println!("SVG     : {file}");
                    }
                    if let Some(ref file) = html_path {
                        println!("HTML    : {file}");
                    }
                    if let Some(ref file) = csv_path {
                        println!("CSV     : {file}");
                    }
                    if let Some(ref file) = sarif_path {
                        println!("SARIF   : {file}");
                    }
                    if let Some(ref file) = junit_path {
                        println!("JUnit   : {file}");
                    }
                    for w in &res.warnings {
                        println!("Warning : {w}");
                    }
                    for w in &res.env_warnings {
                        println!("EnvWarn : {w}");
                    }
                }
                let has_regression = res
                    .candidates
                    .iter()
                    .any(|c| !c.is_baseline && c.verdict == BenchVerdict::Slower);
                if fail_on_regression && has_regression {
                    return Ok(ExitCode::from(2));
                }
                return Ok(ExitCode::SUCCESS);
            }

            if diff_svg_path.is_some() {
                heap_track = true;
            }

            let (res, mut captured_snapshot) = if let Some(base_snap_path) = baseline_snapshot_path
            {
                let cand_cmd = cmd_b_flag
                    .or(bench_cmd)
                    .or_else(|| {
                        if positional.len() == 1 || (saw_double_dash && !positional.is_empty()) {
                            Some(shell_join_tokens(&positional))
                        } else {
                            None
                        }
                    })
                    .ok_or_else(|| {
                        "compare --baseline-snapshot requires a single candidate command (e.g. oa compare --baseline-snapshot main.json -- \"python3 bench.py\")"
                            .to_string()
                    })?;
                compare_against_snapshot(CompareSnapshotParams {
                    path,
                    baseline_snapshot: base_snap_path,
                    cmd: cand_cmd,
                    prepare_cmd,
                    cleanup_cmd,
                    label: label_flag.clone(),
                    env_vars,
                    metric,
                    max_rss_regression,
                    max_wall_regression,
                    pairs,
                    warmup,
                    min_speedup,
                    alpha,
                    pin_core,
                    check_output,
                })?
            } else if let Some(spec) = git_spec {
                let bcmd = bench_cmd
                    .or_else(|| (positional.len() == 1).then(|| positional[0].clone()))
                    .ok_or_else(|| {
                        "compare --git requires --bench <CMD> (e.g. oa compare --git main --bench \"python3 bench.py\")"
                            .to_string()
                    })?;
                let (git_a, git_b) = if let Some((a, b)) = spec.split_once("..") {
                    if a.is_empty() {
                        return Err(format!(
                            "invalid --git range '{spec}': missing base revision"
                        ));
                    }
                    let rev_b = if b.is_empty() {
                        None
                    } else {
                        Some(b.to_string())
                    };
                    (a.to_string(), rev_b)
                } else {
                    (spec, None)
                };
                compare_git_revs_with_snapshot(CompareGitParams {
                    path,
                    git_a,
                    git_b,
                    bench_cmd: bcmd,
                    build_cmd,
                    prepare_cmd,
                    cleanup_cmd,
                    copy_files,
                    env_vars,
                    metric,
                    max_rss_regression,
                    max_wall_regression,
                    pairs,
                    warmup,
                    min_speedup,
                    alpha,
                    pin_core,
                    check_output,
                    heap_track,
                })?
            } else {
                let (cmd_a, cmd_b) = match (cmd_a_flag, cmd_b_flag) {
                    (Some(a), Some(b)) => (a, b),
                    (None, None) if positional.len() == 2 => {
                        (positional[0].clone(), positional[1].clone())
                    }
                    _ => {
                        return Err(
                            "compare requires 2+ commands (oa compare <CMD_A> <CMD_B> [CMD_C ...]), --git <REV> --bench <CMD>, --git-refs <R1,R2,...> --bench <CMD>, --save-snapshot <FILE> -- <CMD>, or --baseline-snapshot <FILE> -- <CMD>"
                                .to_string(),
                        );
                    }
                };
                compare_commands_with_snapshot(CompareParams {
                    path,
                    cmd_a,
                    cmd_b,
                    prepare_cmd,
                    cleanup_cmd,
                    env_vars,
                    metric,
                    max_rss_regression,
                    max_wall_regression,
                    pairs,
                    warmup,
                    min_speedup,
                    alpha,
                    pin_core,
                    check_output,
                    heap_track,
                })?
            };

            if let Some(ref file) = save_snapshot_path {
                if let Some(ref lbl) = label_flag {
                    if !lbl.trim().is_empty() {
                        captured_snapshot.label = lbl.clone();
                    }
                }
                save_snapshot(std::path::Path::new(file), &captured_snapshot)?;
            }

            if let Some(ref file) = svg_path {
                let svg = render_compare_svg(&res, theme);
                write_output_file(file, &svg, "SVG chart")?;
            }
            if let Some(ref file) = diff_svg_path {
                if let Some(ref hd) = res.heap_diff {
                    let svg = render_heap_diff_svg(&res, hd, theme);
                    write_output_file(file, &svg, "heap diff SVG")?;
                }
            }
            if let Some(ref file) = html_path {
                let html = render_compare_html(&res, theme);
                write_output_file(file, &html, "HTML report")?;
            }
            if let Some(ref file) = csv_path {
                let csv = render_compare_csv(&res);
                write_output_file(file, &csv, "CSV samples")?;
            }
            if let Some(ref file) = summary_csv_path {
                let csv = render_compare_csv(&res);
                write_output_file(file, &csv, "CSV samples")?;
            }
            if let Some(ref file) = sarif_path {
                let sarif = render_compare_sarif(&res);
                write_output_file(file, &sarif, "SARIF report")?;
            }
            if let Some(ref file) = junit_path {
                let junit = render_compare_junit(&res);
                write_output_file(file, &junit, "JUnit XML report")?;
            }

            let primary_rendered = match format {
                CompareFormat::Json => Some(format!(
                    "{}\n",
                    serde_json::to_string_pretty(&res).map_err(|e| e.to_string())?
                )),
                CompareFormat::Markdown => {
                    Some(render_compare_markdown_with_footer(&res, !no_footer))
                }
                CompareFormat::Csv => Some(render_compare_csv(&res)),
                CompareFormat::Sarif => Some(render_compare_sarif(&res)),
                CompareFormat::Junit => Some(render_compare_junit(&res)),
                CompareFormat::Text => None,
            };
            if let Some(body) = primary_rendered {
                if let Some(ref file) = out_path {
                    write_output_file(file, &body, "compare report")?;
                    println!("Wrote compare report to {file}");
                } else {
                    print!("{body}");
                }
            } else {
                let unit = match res.metric {
                    MetricTarget::Wall | MetricTarget::Pareto => "ms",
                    MetricTarget::Rss => "KiB",
                };
                println!("Verdict : {:?} (metric {:?})", res.verdict, res.metric);
                if let Some(ref reason) = res.reason {
                    println!("Reason  : {reason}");
                }
                if let Some(ref bcmd) = res.bench_cmd {
                    println!("Bench   : {bcmd}");
                }
                println!(
                    "Cmd A   : {:.2} {unit} median (p95 {:.2} {unit}, MAD {:.2} {unit}, n={})  [{}]",
                    res.stats.baseline.median_ms,
                    res.stats.baseline.p95_ms,
                    res.stats.baseline.mad_ms,
                    res.stats.baseline.count,
                    res.cmd_a
                );
                println!(
                    "Cmd B   : {:.2} {unit} median (p95 {:.2} {unit}, MAD {:.2} {unit}, n={})  [{}]",
                    res.stats.candidate.median_ms,
                    res.stats.candidate.p95_ms,
                    res.stats.candidate.mad_ms,
                    res.stats.candidate.count,
                    res.cmd_b
                );
                println!(
                    "Gain    : {:.2}x paired (95% CI [{:.2}x, {:.2}x], Mann-Whitney p={:.4})",
                    res.stats.paired_ratio_median,
                    res.stats.ci95_low,
                    res.stats.ci95_high,
                    res.stats.mann_whitney_p
                );
                if let (Some(ra), Some(rb)) = (res.peak_rss_a_kb, res.peak_rss_b_kb) {
                    let pct = if ra > 0 {
                        ((rb as f64 - ra as f64) / ra as f64) * 100.0
                    } else {
                        0.0
                    };
                    println!("PeakRSS : {ra} KiB -> {rb} KiB ({pct:+.1}%)");
                }
                if let Some(ref hd) = res.heap_diff {
                    println!(
                        "PeakLive: {:.1} KiB -> {:.1} KiB ({:+.1}%) | Churn: {:.1} KiB -> {:.1} KiB ({:+.1}%)",
                        hd.before_peak_live_kb,
                        hd.after_peak_live_kb,
                        hd.peak_live_delta_pct,
                        hd.before_total_alloc_kb,
                        hd.after_total_alloc_kb,
                        hd.total_alloc_delta_pct,
                    );
                    for s in hd.sites.iter().take(6) {
                        println!(
                            "  {:>+9.1} KiB ({:>+6.1}%)  {}  ({:.1} -> {:.1} KiB)",
                            s.delta_kb, s.delta_pct, s.site, s.before_kb, s.after_kb
                        );
                    }
                }
                println!(
                    "Output  : {} (A={}.. B={}..)",
                    if res.outputs_identical {
                        "identical SHA-256"
                    } else {
                        "differs"
                    },
                    hash_prefix(&res.stdout_sha256_a, 16),
                    hash_prefix(&res.stdout_sha256_b, 16)
                );
                if let Some(ref file) = svg_path {
                    println!("SVG     : {file}");
                }
                if let Some(ref file) = diff_svg_path {
                    if res.heap_diff.is_some() {
                        println!("DiffSVG : {file}");
                    }
                }
                if let Some(ref file) = html_path {
                    println!("HTML    : {file}");
                }
                if let Some(ref file) = csv_path {
                    println!("CSV     : {file}");
                }
                if let Some(ref file) = sarif_path {
                    println!("SARIF   : {file}");
                }
                if let Some(ref file) = junit_path {
                    println!("JUnit   : {file}");
                }
                if let Some(ref file) = save_snapshot_path {
                    println!("Snapshot: {file}");
                }
                for w in &res.warnings {
                    println!("Warning : {w}");
                }
                for w in &res.env_warnings {
                    println!("EnvWarn : {w}");
                }
            }
            if fail_on_regression && res.verdict == BenchVerdict::Slower {
                Ok(ExitCode::from(2))
            } else {
                Ok(ExitCode::SUCCESS)
            }
        }
        "trend" => {
            let mut inputs = Vec::new();
            let mut sort = TrendSort::Time;
            let mut metric = MetricTarget::Wall;
            let mut threshold_pct = 5.0f64;
            let mut alpha = 0.05f64;
            let mut format = TrendFormat::Text;
            let mut theme = SvgTheme::Dark;
            let mut out_path = None;
            let mut csv_out_path = None;
            let mut html_out_path = None;
            let mut sarif_out_path = None;
            let mut junit_out_path = None;
            let mut fail_on_regression = false;

            let mut i = 0;
            while i < rest.len() {
                let (flag, inline) = split_flag_arg(&rest[i]);
                match flag {
                    "-h" | "--help" => {
                        reject_bool_value(flag, inline)?;
                        print_subcommand_help(cmd);
                        return Ok(ExitCode::SUCCESS);
                    }
                    "--" => {
                        inputs.extend(rest[i + 1..].iter().cloned());
                        break;
                    }
                    "--sort" => {
                        let v = take_val(rest, &mut i, inline, "--sort")?;
                        sort = TrendSort::parse_str(&v)?;
                    }
                    "--metric" => {
                        let v = take_val(rest, &mut i, inline, "--metric")?;
                        metric = MetricTarget::parse_str(&v)?;
                    }
                    "--threshold" => {
                        let v = take_val(rest, &mut i, inline, "--threshold")?;
                        threshold_pct = v
                            .parse()
                            .map_err(|_| format!("invalid --threshold value '{v}'"))?;
                    }
                    "--alpha" => {
                        let v = take_val(rest, &mut i, inline, "--alpha")?;
                        alpha = v
                            .parse()
                            .map_err(|_| format!("invalid --alpha value '{v}'"))?;
                    }
                    "--format" => {
                        let v = take_val(rest, &mut i, inline, "--format")?;
                        format = TrendFormat::parse_str(&v)?;
                    }
                    "--csv" => {
                        csv_out_path = Some(take_val(rest, &mut i, inline, "--csv")?);
                    }
                    "--html" => {
                        html_out_path = Some(take_val(rest, &mut i, inline, "--html")?);
                    }
                    "--sarif" => {
                        sarif_out_path = Some(take_val(rest, &mut i, inline, "--sarif")?);
                    }
                    "--junit" => {
                        junit_out_path = Some(take_val(rest, &mut i, inline, "--junit")?);
                    }
                    "--theme" => {
                        let v = take_val(rest, &mut i, inline, "--theme")?;
                        theme = SvgTheme::parse_str(&v)?;
                    }
                    "-o" | "--out" => out_path = Some(take_val(rest, &mut i, inline, "--out")?),
                    "--fail-on-regression" => {
                        reject_bool_value(flag, inline)?;
                        fail_on_regression = true;
                    }
                    "--json" => {
                        reject_bool_value(flag, inline)?;
                        format = TrendFormat::Json;
                    }
                    other if other.starts_with('-') => {
                        return Err(format!("unknown option '{}' for trend", rest[i]));
                    }
                    pos => inputs.push(pos.to_string()),
                }
                i += 1;
            }

            let rep = run_trend(TrendParams {
                inputs,
                sort,
                metric,
                threshold_pct,
                alpha,
            })?;

            if let Some(ref file) = csv_out_path {
                write_output_file(file, &render_trend_csv(&rep), "trend CSV report")?;
            }
            if let Some(ref file) = html_out_path {
                write_output_file(file, &render_trend_html(&rep, theme), "trend HTML report")?;
            }
            if let Some(ref file) = sarif_out_path {
                write_output_file(file, &render_trend_sarif(&rep), "trend SARIF report")?;
            }
            if let Some(ref file) = junit_out_path {
                write_output_file(file, &render_trend_junit(&rep), "trend JUnit XML report")?;
            }

            let rendered = match format {
                TrendFormat::Text => render_trend_text(&rep),
                TrendFormat::Json => format!(
                    "{}\n",
                    serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?
                ),
                TrendFormat::Markdown => render_trend_markdown(&rep),
                TrendFormat::Csv => render_trend_csv(&rep),
                TrendFormat::Html => render_trend_html(&rep, theme),
                TrendFormat::Sarif => render_trend_sarif(&rep),
                TrendFormat::Junit => render_trend_junit(&rep),
            };

            if let Some(ref file) = out_path {
                write_output_file(file, &rendered, "trend report")?;
                println!("Wrote trend report to {file}");
            } else {
                print!("{rendered}");
            }

            if fail_on_regression && rep.regressed {
                Ok(ExitCode::from(2))
            } else {
                Ok(ExitCode::SUCCESS)
            }
        }
        "snapshot-diff" => {
            let mut baseline_flag: Option<String> = None;
            let mut candidate_flag: Option<String> = None;
            let mut positional: Vec<String> = Vec::new();
            let mut metric = MetricTarget::Wall;
            let mut min_speedup_flag: Option<f64> = None;
            let mut min_effect_pct_flag: Option<f64> = None;
            let mut max_regression_pct_flag: Option<f64> = None;
            let mut max_wall_regression_flag: Option<f64> = None;
            let mut max_rss_pct_flag: Option<f64> = None;
            let mut max_rss_regression_flag: Option<f64> = None;
            let mut alpha = 0.01f64;
            let mut check_output = false;
            let mut fail_on_regression = false;
            let mut format = SnapshotDiffFormat::Text;
            let mut theme = SvgTheme::Dark;
            let mut no_footer = false;
            let mut out_path: Option<String> = None;
            let mut html_out_path: Option<String> = None;
            let mut junit_out_path: Option<String> = None;
            let mut sarif_out_path: Option<String> = None;
            let mut csv_out_path: Option<String> = None;
            let mut svg_out_path: Option<String> = None;

            let mut i = 0;
            let mut after_dd = false;
            while i < rest.len() {
                if after_dd {
                    positional.push(rest[i].clone());
                    i += 1;
                    continue;
                }
                if rest[i] == "--" {
                    after_dd = true;
                    i += 1;
                    continue;
                }
                let (flag, inline) = split_flag_arg(&rest[i]);
                match flag {
                    "-h" | "--help" => {
                        reject_bool_value(flag, inline)?;
                        print_subcommand_help(cmd);
                        return Ok(ExitCode::SUCCESS);
                    }
                    "--baseline" | "--base" => {
                        baseline_flag = Some(take_val(rest, &mut i, inline, flag)?);
                    }
                    "--candidate" | "--cand" => {
                        candidate_flag = Some(take_val(rest, &mut i, inline, flag)?);
                    }
                    "--metric" => {
                        let v = take_val(rest, &mut i, inline, "--metric")?;
                        metric = MetricTarget::parse_str(&v)?;
                    }
                    "--min-speedup" => {
                        let v = take_val(rest, &mut i, inline, "--min-speedup")?;
                        let parsed: f64 = v
                            .parse()
                            .map_err(|_| format!("invalid --min-speedup value '{v}'"))?;
                        min_speedup_flag = Some(parsed);
                    }
                    "--min-effect-pct" => {
                        let v = take_val(rest, &mut i, inline, "--min-effect-pct")?;
                        min_effect_pct_flag = Some(parse_non_negative_pct("--min-effect-pct", &v)?);
                    }
                    "--max-regression-pct" => {
                        let v = take_val(rest, &mut i, inline, "--max-regression-pct")?;
                        max_regression_pct_flag =
                            Some(parse_non_negative_pct("--max-regression-pct", &v)?);
                    }
                    "--max-wall-regression" => {
                        let v = take_val(rest, &mut i, inline, "--max-wall-regression")?;
                        let parsed: f64 = v
                            .parse()
                            .map_err(|_| format!("invalid --max-wall-regression value '{v}'"))?;
                        max_wall_regression_flag = Some(parsed);
                    }
                    "--max-rss-pct" => {
                        let v = take_val(rest, &mut i, inline, "--max-rss-pct")?;
                        max_rss_pct_flag = Some(parse_non_negative_pct("--max-rss-pct", &v)?);
                    }
                    "--max-rss-regression" => {
                        let v = take_val(rest, &mut i, inline, "--max-rss-regression")?;
                        let parsed: f64 = v
                            .parse()
                            .map_err(|_| format!("invalid --max-rss-regression value '{v}'"))?;
                        max_rss_regression_flag = Some(parsed);
                    }
                    "--alpha" => {
                        let v = take_val(rest, &mut i, inline, "--alpha")?;
                        alpha = v
                            .parse()
                            .map_err(|_| format!("invalid --alpha value '{v}'"))?;
                    }
                    "--check-output" => {
                        reject_bool_value(flag, inline)?;
                        check_output = true;
                    }
                    "--fail-on-regression" => {
                        reject_bool_value(flag, inline)?;
                        fail_on_regression = true;
                    }
                    "--format" => {
                        let v = take_val(rest, &mut i, inline, "--format")?;
                        format = SnapshotDiffFormat::parse_str(&v)?;
                    }
                    "--html" => {
                        html_out_path = Some(take_val(rest, &mut i, inline, "--html")?);
                    }
                    "--junit" => {
                        junit_out_path = Some(take_val(rest, &mut i, inline, "--junit")?);
                    }
                    "--sarif" => {
                        sarif_out_path = Some(take_val(rest, &mut i, inline, "--sarif")?);
                    }
                    "--csv" => {
                        csv_out_path = Some(take_val(rest, &mut i, inline, "--csv")?);
                    }
                    "--svg" => {
                        svg_out_path = Some(take_val(rest, &mut i, inline, "--svg")?);
                    }
                    "--theme" => {
                        let v = take_val(rest, &mut i, inline, "--theme")?;
                        theme = SvgTheme::parse_str(&v)?;
                    }
                    "--no-footer" => {
                        reject_bool_value(flag, inline)?;
                        no_footer = true;
                    }
                    "-o" | "--out" => {
                        out_path = Some(take_val(rest, &mut i, inline, flag)?);
                    }
                    "--json" => {
                        reject_bool_value(flag, inline)?;
                        format = SnapshotDiffFormat::Json;
                    }
                    other if other.starts_with('-') => {
                        return Err(format!("unknown option '{}' for snapshot-diff", rest[i]));
                    }
                    _ => positional.push(rest[i].clone()),
                }
                i += 1;
            }

            if min_speedup_flag.is_some() && min_effect_pct_flag.is_some() {
                return Err("cannot combine --min-speedup and --min-effect-pct".to_string());
            }
            if max_wall_regression_flag.is_some() && max_regression_pct_flag.is_some() {
                return Err(
                    "cannot combine --max-wall-regression and --max-regression-pct".to_string(),
                );
            }
            if max_rss_regression_flag.is_some() && max_rss_pct_flag.is_some() {
                return Err("cannot combine --max-rss-regression and --max-rss-pct".to_string());
            }

            let mut pos_iter = positional.into_iter();
            let baseline_snapshot = match baseline_flag {
                Some(p) => p,
                None => pos_iter.next().ok_or_else(|| {
                    "snapshot-diff requires <BASE_SNAPSHOT> <CAND_SNAPSHOT> (or --baseline <FILE> --candidate <FILE>)"
                        .to_string()
                })?,
            };
            let candidate_snapshot = match candidate_flag {
                Some(p) => p,
                None => pos_iter.next().ok_or_else(|| {
                    "snapshot-diff requires <BASE_SNAPSHOT> <CAND_SNAPSHOT> (or --baseline <FILE> --candidate <FILE>)"
                        .to_string()
                })?,
            };
            if let Some(extra) = pos_iter.next() {
                return Err(format!(
                    "unexpected extra positional argument '{extra}' for snapshot-diff"
                ));
            }

            let min_speedup = match (min_speedup_flag, min_effect_pct_flag) {
                (Some(r), _) => r,
                (None, Some(pct)) => 1.0 + pct / 100.0,
                (None, None) => 1.03,
            };
            let max_wall_regression = match (max_wall_regression_flag, max_regression_pct_flag) {
                (Some(r), _) => Some(r),
                (None, Some(pct)) => Some(1.0 + pct / 100.0),
                (None, None) => None,
            };
            let max_rss_regression = match (max_rss_regression_flag, max_rss_pct_flag) {
                (Some(r), _) => Some(r),
                (None, Some(pct)) => Some(1.0 + pct / 100.0),
                (None, None) => None,
            };

            let res = diff_snapshots(SnapshotDiffParams {
                baseline_snapshot,
                candidate_snapshot,
                metric,
                max_rss_regression,
                max_wall_regression,
                min_speedup,
                alpha,
                check_output,
            })?;

            if let Some(ref file) = svg_out_path {
                write_output_file(
                    file,
                    &render_compare_svg(&res, theme),
                    "snapshot-diff SVG chart",
                )?;
            }
            if let Some(ref file) = html_out_path {
                write_output_file(
                    file,
                    &render_compare_html(&res, theme),
                    "snapshot-diff HTML report",
                )?;
            }
            if let Some(ref file) = csv_out_path {
                write_output_file(file, &render_compare_csv(&res), "snapshot-diff CSV samples")?;
            }
            if let Some(ref file) = sarif_out_path {
                write_output_file(
                    file,
                    &render_compare_sarif(&res),
                    "snapshot-diff SARIF report",
                )?;
            }
            if let Some(ref file) = junit_out_path {
                write_output_file(
                    file,
                    &render_compare_junit(&res),
                    "snapshot-diff JUnit XML report",
                )?;
            }

            let rendered = match format {
                SnapshotDiffFormat::Text => {
                    let mut txt = render_snapshot_diff_text(&res);
                    if let Some(ref file) = svg_out_path {
                        txt.push_str(&format!("SVG     : {file}\n"));
                    }
                    if let Some(ref file) = html_out_path {
                        txt.push_str(&format!("HTML    : {file}\n"));
                    }
                    if let Some(ref file) = csv_out_path {
                        txt.push_str(&format!("CSV     : {file}\n"));
                    }
                    if let Some(ref file) = sarif_out_path {
                        txt.push_str(&format!("SARIF   : {file}\n"));
                    }
                    if let Some(ref file) = junit_out_path {
                        txt.push_str(&format!("JUnit   : {file}\n"));
                    }
                    txt
                }
                SnapshotDiffFormat::Json => format!(
                    "{}\n",
                    serde_json::to_string_pretty(&res).map_err(|e| e.to_string())?
                ),
                SnapshotDiffFormat::Markdown => {
                    render_compare_markdown_with_footer(&res, !no_footer)
                }
                SnapshotDiffFormat::Html => render_compare_html(&res, theme),
                SnapshotDiffFormat::Junit => render_compare_junit(&res),
                SnapshotDiffFormat::Sarif => render_compare_sarif(&res),
                SnapshotDiffFormat::Csv => render_compare_csv(&res),
                SnapshotDiffFormat::Svg => render_compare_svg(&res, theme),
            };

            if let Some(ref file) = out_path {
                write_output_file(file, &rendered, "snapshot-diff report")?;
                println!("Wrote snapshot-diff report to {file}");
            } else {
                print!("{rendered}");
            }

            if fail_on_regression && res.verdict == BenchVerdict::Slower {
                Ok(ExitCode::from(2))
            } else {
                Ok(ExitCode::SUCCESS)
            }
        }
        "snapshot-info" => {
            let mut inputs: Vec<String> = Vec::new();
            let mut sort = SnapshotInfoSort::None;
            let mut format = SnapshotInfoFormat::Text;
            let mut out_path: Option<String> = None;
            let mut csv_out_path: Option<String> = None;

            let mut i = 0;
            let mut after_dd = false;
            while i < rest.len() {
                if after_dd {
                    inputs.push(rest[i].clone());
                    i += 1;
                    continue;
                }
                if rest[i] == "--" {
                    after_dd = true;
                    i += 1;
                    continue;
                }
                let (flag, inline) = split_flag_arg(&rest[i]);
                match flag {
                    "-h" | "--help" => {
                        reject_bool_value(flag, inline)?;
                        print_subcommand_help(cmd);
                        return Ok(ExitCode::SUCCESS);
                    }
                    "--sort-by" | "--sort" => {
                        let v = take_val(rest, &mut i, inline, flag)?;
                        sort = SnapshotInfoSort::parse_str(&v)?;
                    }
                    "--format" => {
                        let v = take_val(rest, &mut i, inline, "--format")?;
                        format = SnapshotInfoFormat::parse_str(&v)?;
                    }
                    "--csv" => {
                        csv_out_path = Some(take_val(rest, &mut i, inline, "--csv")?);
                    }
                    "-o" | "--out" => {
                        out_path = Some(take_val(rest, &mut i, inline, flag)?);
                    }
                    "--json" => {
                        reject_bool_value(flag, inline)?;
                        format = SnapshotInfoFormat::Json;
                    }
                    other if other.starts_with('-') => {
                        return Err(format!("unknown option '{}' for snapshot-info", rest[i]));
                    }
                    _ => inputs.push(rest[i].clone()),
                }
                i += 1;
            }

            let rep = inspect_snapshots(&inputs, sort)?;

            if let Some(ref file) = csv_out_path {
                write_output_file(
                    file,
                    &render_snapshot_info_csv(&rep),
                    "snapshot-info CSV report",
                )?;
            }

            let rendered = match format {
                SnapshotInfoFormat::Text => render_snapshot_info_text(&rep),
                SnapshotInfoFormat::Json => format!(
                    "{}\n",
                    serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?
                ),
                SnapshotInfoFormat::Markdown => render_snapshot_info_markdown(&rep),
                SnapshotInfoFormat::Csv => render_snapshot_info_csv(&rep),
            };

            if let Some(ref file) = out_path {
                write_output_file(file, &rendered, "snapshot-info report")?;
                println!("Wrote snapshot-info report to {file}");
            } else {
                print!("{rendered}");
            }

            Ok(ExitCode::SUCCESS)
        }
        "suite" => {
            let mut config_path: Option<String> = None;
            let mut filters: Vec<String> = Vec::new();
            let mut tags: Vec<String> = Vec::new();
            let mut init_mode = false;
            let mut force = false;
            let mut list_only = false;
            let mut dry_run = false;
            let mut fail_fast = false;
            let mut timeout_secs = None;
            let mut summary = false;
            let mut save_snapshots_dir: Option<String> = None;
            let mut format = SuiteFormat::Text;
            let mut theme = SvgTheme::Dark;
            let mut out_path: Option<String> = None;
            let mut csv_out_path: Option<String> = None;
            let mut html_out_path: Option<String> = None;
            let mut sarif_out_path: Option<String> = None;
            let mut junit_out_path: Option<String> = None;
            let mut prepare_cmd: Option<String> = None;
            let mut cleanup_cmd: Option<String> = None;

            let mut i = 0;
            let mut after_dd = false;
            while i < rest.len() {
                if after_dd {
                    if config_path.is_some() {
                        return Err(format!(
                            "unexpected extra positional argument '{}' for suite",
                            rest[i]
                        ));
                    }
                    config_path = Some(rest[i].clone());
                    i += 1;
                    continue;
                }
                if rest[i] == "--" {
                    after_dd = true;
                    i += 1;
                    continue;
                }
                let (flag, inline) = split_flag_arg(&rest[i]);
                match flag {
                    "-h" | "--help" => {
                        reject_bool_value(flag, inline)?;
                        print_subcommand_help(cmd);
                        return Ok(ExitCode::SUCCESS);
                    }
                    "--init" => {
                        reject_bool_value(flag, inline)?;
                        init_mode = true;
                    }
                    "--force" => {
                        reject_bool_value(flag, inline)?;
                        force = true;
                    }
                    "--list" => {
                        reject_bool_value(flag, inline)?;
                        list_only = true;
                    }
                    "--config" => {
                        config_path = Some(take_val(rest, &mut i, inline, "--config")?);
                    }
                    "--filter" => {
                        filters.push(take_val(rest, &mut i, inline, "--filter")?);
                    }
                    "--tag" => {
                        tags.push(take_val(rest, &mut i, inline, "--tag")?);
                    }
                    "--dry-run" => {
                        reject_bool_value(flag, inline)?;
                        dry_run = true;
                    }
                    "--fail-fast" => {
                        reject_bool_value(flag, inline)?;
                        fail_fast = true;
                    }
                    "--timeout" => {
                        let v = take_val(rest, &mut i, inline, "--timeout")?;
                        timeout_secs = Some(parse_timeout_secs(&v)?);
                    }
                    "--prepare" => {
                        let v = take_val(rest, &mut i, inline, "--prepare")?;
                        prepare_cmd = Some(normalize_prepare_cmd(&v)?);
                    }
                    "--cleanup" => {
                        let v = take_val(rest, &mut i, inline, "--cleanup")?;
                        cleanup_cmd = Some(normalize_cleanup_cmd(&v)?);
                    }
                    "--summary" => {
                        reject_bool_value(flag, inline)?;
                        summary = true;
                    }
                    "--save-snapshots" => {
                        save_snapshots_dir =
                            Some(take_val(rest, &mut i, inline, "--save-snapshots")?);
                    }
                    "--format" => {
                        let v = take_val(rest, &mut i, inline, "--format")?;
                        format = SuiteFormat::parse_str(&v)?;
                    }
                    "--csv" => {
                        csv_out_path = Some(take_val(rest, &mut i, inline, "--csv")?);
                    }
                    "--html" => {
                        html_out_path = Some(take_val(rest, &mut i, inline, "--html")?);
                    }
                    "--sarif" => {
                        sarif_out_path = Some(take_val(rest, &mut i, inline, "--sarif")?);
                    }
                    "--junit" => {
                        junit_out_path = Some(take_val(rest, &mut i, inline, "--junit")?);
                    }
                    "--theme" => {
                        let v = take_val(rest, &mut i, inline, "--theme")?;
                        theme = SvgTheme::parse_str(&v)?;
                    }
                    "-o" | "--out" => {
                        out_path = Some(take_val(rest, &mut i, inline, flag)?);
                    }
                    "--json" => {
                        reject_bool_value(flag, inline)?;
                        format = SuiteFormat::Json;
                    }
                    other if other.starts_with('-') => {
                        return Err(format!("unknown option '{}' for suite", rest[i]));
                    }
                    _ => {
                        if config_path.is_some() {
                            return Err(format!(
                                "unexpected extra positional argument '{}' for suite",
                                rest[i]
                            ));
                        }
                        config_path = Some(rest[i].clone());
                    }
                }
                i += 1;
            }

            if init_mode {
                let target = config_path
                    .or(out_path)
                    .unwrap_or_else(|| "oa.toml".to_string());
                let overwritten = init_suite_config(std::path::Path::new(&target), force)?;
                if format == SuiteFormat::Json {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&serde_json::json!({
                            "path": target,
                            "overwritten": overwritten,
                        }))
                        .map_err(|e| e.to_string())?
                    );
                } else {
                    println!("Wrote starter suite config to {target}");
                    println!("Validate with: oa suite {target} --dry-run");
                }
                return Ok(ExitCode::SUCCESS);
            }

            if list_only {
                let cfg = config_path.unwrap_or_else(|| "oa.toml".to_string());
                let rep = list_suite(&cfg, &filters, &tags)?;
                if let Some(ref file) = csv_out_path {
                    write_output_file(file, &render_suite_list_csv(&rep), "suite list CSV")?;
                }
                let rendered = match format {
                    SuiteFormat::Text => render_suite_list_text(&rep),
                    SuiteFormat::Json => format!(
                        "{}\n",
                        serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?
                    ),
                    SuiteFormat::Markdown => render_suite_list_markdown(&rep),
                    SuiteFormat::Csv => render_suite_list_csv(&rep),
                    SuiteFormat::Html | SuiteFormat::Sarif | SuiteFormat::Junit => {
                        return Err(
                            "oa suite --list supports --format text, json, md, markdown, or csv"
                                .to_string(),
                        );
                    }
                };
                if let Some(ref file) = out_path {
                    write_output_file(file, &rendered, "suite list report")?;
                    println!("Wrote suite list report to {file}");
                } else {
                    print!("{rendered}");
                }
                return Ok(ExitCode::SUCCESS);
            }

            let rep = run_suite(SuiteRunParams {
                config_path: config_path.unwrap_or_else(|| "oa.toml".to_string()),
                filters,
                tags,
                dry_run,
                fail_fast,
                save_snapshots_dir,
                timeout_secs,
                prepare_cmd,
                cleanup_cmd,
            })?;

            let write_suite_file = |file: &str, body: &str| -> Result<(), String> {
                if let Some(parent) = std::path::Path::new(file).parent() {
                    if !parent.as_os_str().is_empty() {
                        fs::create_dir_all(parent).map_err(|e| {
                            format!(
                                "failed to create directory '{}' for suite output: {e}",
                                parent.display()
                            )
                        })?;
                    }
                }
                fs::write(file, body)
                    .map_err(|e| format!("failed to write suite report to '{file}': {e}"))
            };

            if let Some(ref file) = csv_out_path {
                let csv_body = if summary {
                    render_suite_summary_csv(&rep)
                } else {
                    render_suite_csv(&rep)
                };
                write_suite_file(file, &csv_body)?;
            }
            if let Some(ref file) = html_out_path {
                write_suite_file(file, &render_suite_html(&rep, theme))?;
            }
            if let Some(ref file) = sarif_out_path {
                write_suite_file(file, &render_suite_sarif(&rep))?;
            }
            if let Some(ref file) = junit_out_path {
                write_suite_file(file, &render_suite_junit(&rep))?;
            }

            let rendered = match (format, summary) {
                (SuiteFormat::Text, true) => render_suite_summary_text(&rep),
                (SuiteFormat::Text, false) => render_suite_text(&rep),
                (SuiteFormat::Json, true) => format!(
                    "{}\n",
                    serde_json::to_string_pretty(&summarize_suite(&rep))
                        .map_err(|e| e.to_string())?
                ),
                (SuiteFormat::Json, false) => format!(
                    "{}\n",
                    serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?
                ),
                (SuiteFormat::Markdown, true) => render_suite_summary_markdown(&rep),
                (SuiteFormat::Markdown, false) => render_suite_markdown(&rep),
                (SuiteFormat::Csv, true) => render_suite_summary_csv(&rep),
                (SuiteFormat::Csv, false) => render_suite_csv(&rep),
                (SuiteFormat::Html, _) => render_suite_html(&rep, theme),
                (SuiteFormat::Sarif, _) => render_suite_sarif(&rep),
                (SuiteFormat::Junit, _) => render_suite_junit(&rep),
            };

            if let Some(ref file) = out_path {
                write_suite_file(file, &rendered)?;
                println!("Wrote suite report to {file}");
            } else {
                print!("{rendered}");
            }

            if rep.passed {
                Ok(ExitCode::SUCCESS)
            } else {
                Ok(ExitCode::from(2))
            }
        }
        "bisect" => {
            let mut good_ref = None;
            let mut bad_ref = None;
            let mut bench_cmd = None;
            let mut build_cmd = None;
            let mut prepare_cmd = None;
            let mut cleanup_cmd = None;
            let mut copy_files = Vec::new();
            let mut env_vars = Vec::new();
            let mut runs = 7usize;
            let mut warmup = 1usize;
            let mut threshold_pct = 5.0f64;
            let mut alpha = 0.05f64;
            let mut max_rss_regression_pct = None;
            let mut pin_core = None;
            let mut timeout_secs = None;
            let mut check_output = false;
            let mut format = BisectFormat::Text;
            let mut out_path = None;
            let mut markdown_path = None;
            let mut csv_path = None;
            let mut html_path = None;
            let mut theme = SvgTheme::Dark;
            let mut path = None;

            let mut i = 0;
            while i < rest.len() {
                let (flag, inline) = split_flag_arg(&rest[i]);
                match flag {
                    "-h" | "--help" => {
                        reject_bool_value(flag, inline)?;
                        print_subcommand_help(cmd);
                        return Ok(ExitCode::SUCCESS);
                    }
                    "--good" => good_ref = Some(take_val(rest, &mut i, inline, "--good")?),
                    "--bad" => bad_ref = Some(take_val(rest, &mut i, inline, "--bad")?),
                    "--bench" => bench_cmd = Some(take_val(rest, &mut i, inline, "--bench")?),
                    "--build" => build_cmd = Some(take_val(rest, &mut i, inline, "--build")?),
                    "--prepare" => {
                        let v = take_val(rest, &mut i, inline, "--prepare")?;
                        prepare_cmd = Some(normalize_prepare_cmd(&v)?);
                    }
                    "--cleanup" => {
                        let v = take_val(rest, &mut i, inline, "--cleanup")?;
                        cleanup_cmd = Some(normalize_cleanup_cmd(&v)?);
                    }
                    "--copy" => copy_files.push(take_val(rest, &mut i, inline, "--copy")?),
                    "--env" => {
                        let v = take_val(rest, &mut i, inline, "--env")?;
                        env_vars.push(parse_env_pair(&v)?);
                    }
                    "--runs" => {
                        let v = take_val(rest, &mut i, inline, "--runs")?;
                        runs = v
                            .parse()
                            .map_err(|_| format!("invalid --runs value '{v}'"))?;
                    }
                    "--warmup" => {
                        let v = take_val(rest, &mut i, inline, "--warmup")?;
                        warmup = v
                            .parse()
                            .map_err(|_| format!("invalid --warmup value '{v}'"))?;
                    }
                    "--threshold" => {
                        let v = take_val(rest, &mut i, inline, "--threshold")?;
                        threshold_pct = v
                            .parse()
                            .map_err(|_| format!("invalid --threshold value '{v}'"))?;
                    }
                    "--alpha" => {
                        let v = take_val(rest, &mut i, inline, "--alpha")?;
                        alpha = v
                            .parse()
                            .map_err(|_| format!("invalid --alpha value '{v}'"))?;
                    }
                    "--max-rss-regression" => {
                        let v = take_val(rest, &mut i, inline, "--max-rss-regression")?;
                        max_rss_regression_pct =
                            Some(v.parse().map_err(|_| {
                                format!("invalid --max-rss-regression value '{v}'")
                            })?);
                    }
                    "--pin-core" => {
                        let v = take_val(rest, &mut i, inline, "--pin-core")?;
                        pin_core = Some(
                            v.parse()
                                .map_err(|_| format!("invalid --pin-core value '{v}'"))?,
                        );
                    }
                    "--timeout" => {
                        let v = take_val(rest, &mut i, inline, "--timeout")?;
                        timeout_secs = Some(parse_timeout_secs(&v)?);
                    }
                    "--check-output" => {
                        reject_bool_value(flag, inline)?;
                        check_output = true;
                    }
                    "--format" => {
                        let v = take_val(rest, &mut i, inline, "--format")?;
                        format = BisectFormat::parse_str(&v)?;
                    }
                    "-o" | "--out" => out_path = Some(take_val(rest, &mut i, inline, flag)?),
                    "--markdown" => {
                        markdown_path = Some(take_val(rest, &mut i, inline, "--markdown")?)
                    }
                    "--csv" => csv_path = Some(take_val(rest, &mut i, inline, "--csv")?),
                    "--html" => html_path = Some(take_val(rest, &mut i, inline, "--html")?),
                    "--theme" => {
                        let v = take_val(rest, &mut i, inline, "--theme")?;
                        theme = SvgTheme::parse_str(&v)?;
                    }
                    "--path" => path = Some(take_val(rest, &mut i, inline, "--path")?),
                    "--json" => {
                        reject_bool_value(flag, inline)?;
                        format = BisectFormat::Json;
                    }
                    _ => return Err(format!("unknown option '{}' for bisect", rest[i])),
                }
                i += 1;
            }

            let good_ref = good_ref.ok_or_else(|| "bisect requires --good <REF>".to_string())?;
            let bad_ref = bad_ref.ok_or_else(|| "bisect requires --bad <REF>".to_string())?;
            let bench_cmd = bench_cmd.ok_or_else(|| "bisect requires --bench <CMD>".to_string())?;

            let _timeout_guard = ScopedCommandTimeout::from_secs(timeout_secs);
            let res = bisect_regression(BisectParams {
                path,
                good_ref,
                bad_ref,
                bench_cmd,
                build_cmd,
                prepare_cmd,
                cleanup_cmd,
                copy_files,
                env_vars,
                runs,
                warmup,
                threshold_pct,
                alpha,
                max_rss_regression_pct,
                pin_core,
                check_output,
            })?;

            let write_bisect_file = |file: &str, body: &str, kind: &str| -> Result<(), String> {
                if let Some(parent) = std::path::Path::new(file).parent() {
                    if !parent.as_os_str().is_empty() {
                        fs::create_dir_all(parent).map_err(|e| {
                            format!(
                                "failed to create directory '{}' for bisect {kind}: {e}",
                                parent.display()
                            )
                        })?;
                    }
                }
                fs::write(file, body)
                    .map_err(|e| format!("failed to write bisect {kind} to '{file}': {e}"))
            };

            if let Some(ref file) = markdown_path {
                let md = render_bisect_markdown(&res);
                write_bisect_file(file, &md, "Markdown")?;
            }
            if let Some(ref file) = csv_path {
                let csv = render_bisect_csv(&res);
                write_bisect_file(file, &csv, "CSV")?;
            }
            if let Some(ref file) = html_path {
                let html = render_bisect_html(&res, theme);
                write_bisect_file(file, &html, "HTML")?;
            }

            let rendered = match format {
                BisectFormat::Text => {
                    let mut text = render_bisect_text(&res);
                    if let Some(ref file) = markdown_path {
                        text.push_str(&format!("Markdown: {file}\n"));
                    }
                    if let Some(ref file) = csv_path {
                        text.push_str(&format!("CSV     : {file}\n"));
                    }
                    if let Some(ref file) = html_path {
                        text.push_str(&format!("HTML    : {file}\n"));
                    }
                    text
                }
                BisectFormat::Json => format!(
                    "{}\n",
                    serde_json::to_string_pretty(&res).map_err(|e| e.to_string())?
                ),
                BisectFormat::Markdown => render_bisect_markdown(&res),
                BisectFormat::Csv => render_bisect_csv(&res),
                BisectFormat::Html => render_bisect_html(&res, theme),
            };

            if let Some(ref file) = out_path {
                write_bisect_file(file, &rendered, "report")?;
                println!("Wrote bisect report to {file}");
            } else {
                print!("{rendered}");
            }
            Ok(ExitCode::SUCCESS)
        }
        "discover" => {
            let mut path = None;
            let mut format = DiscoverFormat::Text;
            let mut csv_file: Option<String> = None;
            let mut out_file: Option<String> = None;
            let mut i = 0;
            while i < rest.len() {
                let (flag, inline) = split_flag_arg(&rest[i]);
                match flag {
                    "-h" | "--help" => {
                        reject_bool_value(flag, inline)?;
                        print_subcommand_help(cmd);
                        return Ok(ExitCode::SUCCESS);
                    }
                    "--path" => path = Some(take_val(rest, &mut i, inline, "--path")?),
                    "--format" => {
                        let v = take_val(rest, &mut i, inline, "--format")?;
                        format = DiscoverFormat::parse_str(&v)?;
                    }
                    "--markdown" | "--md" => {
                        reject_bool_value(flag, inline)?;
                        format = DiscoverFormat::Markdown;
                    }
                    "--csv" => csv_file = Some(take_val(rest, &mut i, inline, "--csv")?),
                    "-o" | "--out" => out_file = Some(take_val(rest, &mut i, inline, flag)?),
                    "--json" => {
                        reject_bool_value(flag, inline)?;
                        format = DiscoverFormat::Json;
                    }
                    _ => return Err(format!("unknown option '{}' for discover", rest[i])),
                }
                i += 1;
            }
            let rep = discover_repo(path.as_deref())?;
            if let Some(ref csv_path) = csv_file {
                write_output_file(csv_path, &render_discover_csv(&rep), "discover CSV")?;
            }
            let body = match format {
                DiscoverFormat::Text => render_discover_text(&rep),
                DiscoverFormat::Json => {
                    let mut s = serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?;
                    s.push('\n');
                    s
                }
                DiscoverFormat::Markdown => render_discover_markdown(&rep),
                DiscoverFormat::Csv => render_discover_csv(&rep),
            };
            if let Some(ref file) = out_file {
                write_output_file(file, &body, "discover output")?;
            } else if csv_file.is_none() || !matches!(format, DiscoverFormat::Text) {
                print!("{body}");
            }
            Ok(ExitCode::SUCCESS)
        }
        "benchgen" => {
            let mut path = None;
            let mut target_ms = None;
            let mut out_path = None;
            let mut force = false;
            let mut skip_verify = false;
            let mut as_json = false;
            let mut i = 0;
            while i < rest.len() {
                let (flag, inline) = split_flag_arg(&rest[i]);
                match flag {
                    "-h" | "--help" => {
                        reject_bool_value(flag, inline)?;
                        print_subcommand_help(cmd);
                        return Ok(ExitCode::SUCCESS);
                    }
                    "--target-ms" => {
                        let v = take_val(rest, &mut i, inline, "--target-ms")?;
                        target_ms = Some(
                            v.parse()
                                .map_err(|_| format!("invalid --target-ms value '{v}'"))?,
                        );
                    }
                    "--out" => out_path = Some(take_val(rest, &mut i, inline, "--out")?),
                    "--force" => {
                        reject_bool_value(flag, inline)?;
                        force = true;
                    }
                    "--skip-verify" => {
                        reject_bool_value(flag, inline)?;
                        skip_verify = true;
                    }
                    "--path" => path = Some(take_val(rest, &mut i, inline, "--path")?),
                    "--json" => {
                        reject_bool_value(flag, inline)?;
                        as_json = true;
                    }
                    _ => return Err(format!("unknown option '{}' for benchgen", rest[i])),
                }
                i += 1;
            }
            let rep = generate_benchmark(BenchGenParams {
                path,
                target_ms,
                out_path,
                force,
                skip_verify,
            })?;
            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?
                );
            } else {
                println!(
                    "Generated benchmark ({}, strategy: {})",
                    rep.language, rep.strategy
                );
                if let Some(ref hp) = rep.harness_path {
                    println!("  Harness     : {hp}");
                }
                println!("  Bench cmd   : {}", rep.bench_cmd);
                if rep.verified {
                    let rss_str = rep
                        .peak_rss_kb
                        .map(|kb| format!("{kb} KiB"))
                        .unwrap_or_else(|| "n/a".to_string());
                    let det_label = if rep.deterministic {
                        "deterministic"
                    } else {
                        "timing-output-varies (use --test for equivalence)"
                    };
                    println!(
                        "  Verified    : {} | median {:.2} ms | peak RSS {rss_str} | SHA-256 {}",
                        det_label,
                        rep.median_ms.unwrap_or(0.0),
                        rep.stdout_sha256
                            .as_deref()
                            .map(|s| hash_prefix(s, 16))
                            .unwrap_or("-")
                    );
                }
                println!("  Next        : {}", rep.recommended_run_cmd);
                for n in &rep.notes {
                    println!("  Note: {n}");
                }
            }
            Ok(ExitCode::SUCCESS)
        }
        "run" => {
            let mut agent = "claude".to_string();
            let mut agent_cmd = None;
            let mut bench_cmd = None;
            let mut test_cmd = None;
            let mut build_cmd = None;
            let mut prepare_cmd = None;
            let mut cleanup_cmd = None;
            let mut profile_cmd = None;
            let mut metric = MetricTarget::Pareto;
            let mut max_rss_regression = None;
            let mut max_wall_regression = None;
            let mut max_iters = 6usize;
            let mut max_stale = 2usize;
            let mut pairs = 10usize;
            let mut warmup = 2usize;
            let mut min_speedup = 1.03;
            let mut alpha = 0.01;
            let mut pin_core = None;
            let mut timeout_secs = None;
            let mut allow_dirty = false;
            let mut dry_run = false;
            let mut heap_track = false;
            let mut path = None;
            let mut as_json = false;

            let mut i = 0;
            while i < rest.len() {
                let (flag, inline) = split_flag_arg(&rest[i]);
                match flag {
                    "-h" | "--help" => {
                        reject_bool_value(flag, inline)?;
                        print_subcommand_help(cmd);
                        return Ok(ExitCode::SUCCESS);
                    }
                    "--agent" => agent = take_val(rest, &mut i, inline, "--agent")?,
                    "--agent-cmd" => {
                        agent_cmd = Some(take_val(rest, &mut i, inline, "--agent-cmd")?)
                    }
                    "--bench" => bench_cmd = Some(take_val(rest, &mut i, inline, "--bench")?),
                    "--test" => test_cmd = Some(take_val(rest, &mut i, inline, "--test")?),
                    "--build" => build_cmd = Some(take_val(rest, &mut i, inline, "--build")?),
                    "--prepare" => {
                        let v = take_val(rest, &mut i, inline, "--prepare")?;
                        prepare_cmd = Some(normalize_prepare_cmd(&v)?);
                    }
                    "--cleanup" => {
                        let v = take_val(rest, &mut i, inline, "--cleanup")?;
                        cleanup_cmd = Some(normalize_cleanup_cmd(&v)?);
                    }
                    "--profile-cmd" => {
                        profile_cmd = Some(take_val(rest, &mut i, inline, "--profile-cmd")?)
                    }
                    "--metric" => {
                        let v = take_val(rest, &mut i, inline, "--metric")?;
                        metric = MetricTarget::parse_str(&v)?;
                    }
                    "--max-rss-regression" => {
                        let v = take_val(rest, &mut i, inline, "--max-rss-regression")?;
                        max_rss_regression =
                            Some(v.parse().map_err(|_| {
                                format!("invalid --max-rss-regression value '{v}'")
                            })?);
                    }
                    "--max-wall-regression" => {
                        let v = take_val(rest, &mut i, inline, "--max-wall-regression")?;
                        max_wall_regression =
                            Some(v.parse().map_err(|_| {
                                format!("invalid --max-wall-regression value '{v}'")
                            })?);
                    }
                    "--max-iters" => {
                        let v = take_val(rest, &mut i, inline, "--max-iters")?;
                        max_iters = v
                            .parse()
                            .map_err(|_| format!("invalid --max-iters value '{v}'"))?;
                    }
                    "--max-stale" => {
                        let v = take_val(rest, &mut i, inline, "--max-stale")?;
                        max_stale = v
                            .parse()
                            .map_err(|_| format!("invalid --max-stale value '{v}'"))?;
                    }
                    "--pairs" => {
                        let v = take_val(rest, &mut i, inline, "--pairs")?;
                        pairs = v
                            .parse()
                            .map_err(|_| format!("invalid --pairs value '{v}'"))?;
                    }
                    "--warmup" => {
                        let v = take_val(rest, &mut i, inline, "--warmup")?;
                        warmup = v
                            .parse()
                            .map_err(|_| format!("invalid --warmup value '{v}'"))?;
                    }
                    "--min-speedup" => {
                        let v = take_val(rest, &mut i, inline, "--min-speedup")?;
                        min_speedup = v
                            .parse()
                            .map_err(|_| format!("invalid --min-speedup value '{v}'"))?;
                    }
                    "--alpha" => {
                        let v = take_val(rest, &mut i, inline, "--alpha")?;
                        alpha = v
                            .parse()
                            .map_err(|_| format!("invalid --alpha value '{v}'"))?;
                    }
                    "--pin-core" => {
                        let v = take_val(rest, &mut i, inline, "--pin-core")?;
                        pin_core = Some(
                            v.parse()
                                .map_err(|_| format!("invalid --pin-core value '{v}'"))?,
                        );
                    }
                    "--timeout" => {
                        let v = take_val(rest, &mut i, inline, "--timeout")?;
                        timeout_secs = Some(parse_timeout_secs(&v)?);
                    }
                    "--allow-dirty" => {
                        reject_bool_value(flag, inline)?;
                        allow_dirty = true;
                    }
                    "--dry-run" => {
                        reject_bool_value(flag, inline)?;
                        dry_run = true;
                    }
                    "--heap-track" => {
                        reject_bool_value(flag, inline)?;
                        heap_track = true;
                    }
                    "--path" => path = Some(take_val(rest, &mut i, inline, "--path")?),
                    "--json" => {
                        reject_bool_value(flag, inline)?;
                        as_json = true;
                    }
                    _ => return Err(format!("unknown option '{}' for run", rest[i])),
                }
                i += 1;
            }

            let _timeout_guard = ScopedCommandTimeout::from_secs(timeout_secs);
            let rep = run_autonomous_loop(AutoRunParams {
                path,
                agent,
                agent_cmd,
                bench_cmd,
                test_cmd,
                build_cmd,
                prepare_cmd,
                cleanup_cmd,
                profile_cmd,
                metric,
                max_rss_regression,
                max_wall_regression,
                max_iters,
                max_stale,
                pairs,
                warmup,
                min_speedup,
                alpha,
                pin_core,
                allow_dirty,
                dry_run,
                heap_track,
            })?;

            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?
                );
            } else {
                println!(
                    "oa run ({}, metric {:?}): {} kept, {} reverted, {:.2}x cumulative ({})",
                    rep.agent,
                    rep.metric,
                    rep.kept_count,
                    rep.reverted_count,
                    rep.cumulative_gain,
                    rep.stopped_reason
                );
                for it in &rep.iterations {
                    println!(
                        "  iter #{}: [{}] {} ({})",
                        it.iteration, it.action, it.hypothesis, it.verdict
                    );
                }
                if let Some(ref art) = rep.artifacts_dir {
                    println!("Artifacts: {art} (REPORT.md, bench.svg, optimization.patch)");
                }
            }
            Ok(ExitCode::SUCCESS)
        }
        "demo" => {
            let mut as_json = false;
            for arg in rest {
                let (flag, inline) = split_flag_arg(arg);
                match flag {
                    "-h" | "--help" => {
                        reject_bool_value(flag, inline)?;
                        print_subcommand_help(cmd);
                        return Ok(ExitCode::SUCCESS);
                    }
                    "--json" => {
                        reject_bool_value(flag, inline)?;
                        as_json = true;
                    }
                    _ => return Err(format!("unknown option '{arg}' for demo")),
                }
            }
            let res = demo::run_demo(as_json)?;
            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&res).map_err(|e| e.to_string())?
                );
            }
            Ok(ExitCode::SUCCESS)
        }
        "doctor" => {
            let mut format = DoctorFormat::Text;
            let mut csv_file: Option<String> = None;
            let mut out_file: Option<String> = None;
            let mut i = 0;
            while i < rest.len() {
                let (flag, inline) = split_flag_arg(&rest[i]);
                match flag {
                    "-h" | "--help" => {
                        reject_bool_value(flag, inline)?;
                        print_subcommand_help(cmd);
                        return Ok(ExitCode::SUCCESS);
                    }
                    "--format" => {
                        let v = take_val(rest, &mut i, inline, "--format")?;
                        format = DoctorFormat::parse_str(&v)?;
                    }
                    "--markdown" | "--md" => {
                        reject_bool_value(flag, inline)?;
                        format = DoctorFormat::Markdown;
                    }
                    "--csv" => csv_file = Some(take_val(rest, &mut i, inline, "--csv")?),
                    "-o" | "--out" => out_file = Some(take_val(rest, &mut i, inline, flag)?),
                    "--json" => {
                        reject_bool_value(flag, inline)?;
                        format = DoctorFormat::Json;
                    }
                    _ => return Err(format!("unknown option '{}' for doctor", rest[i])),
                }
                i += 1;
            }
            let rep = doctor::run_doctor();
            if let Some(ref csv_path) = csv_file {
                write_output_file(csv_path, &render_doctor_csv(&rep), "doctor CSV")?;
            }
            let body = match format {
                DoctorFormat::Text => render_doctor_text(&rep),
                DoctorFormat::Json => {
                    let mut s = serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?;
                    s.push('\n');
                    s
                }
                DoctorFormat::Markdown => render_doctor_markdown(&rep),
                DoctorFormat::Csv => render_doctor_csv(&rep),
            };
            if let Some(ref file) = out_file {
                write_output_file(file, &body, "doctor output")?;
            } else if csv_file.is_none() || !matches!(format, DoctorFormat::Text) {
                print!("{body}");
            }
            Ok(ExitCode::SUCCESS)
        }
        "setup" => {
            let mut agent = "all".to_string();
            let mut dry_run = false;
            let mut as_json = false;
            let mut i = 0;
            while i < rest.len() {
                let (flag, inline) = split_flag_arg(&rest[i]);
                match flag {
                    "-h" | "--help" => {
                        reject_bool_value(flag, inline)?;
                        print_subcommand_help(cmd);
                        return Ok(ExitCode::SUCCESS);
                    }
                    "--agent" => agent = take_val(rest, &mut i, inline, "--agent")?,
                    "--dry-run" => {
                        reject_bool_value(flag, inline)?;
                        dry_run = true;
                    }
                    "--json" => {
                        reject_bool_value(flag, inline)?;
                        as_json = true;
                    }
                    "--yes" => {
                        reject_bool_value(flag, inline)?;
                    }
                    _ => return Err(format!("unknown option '{}' for setup", rest[i])),
                }
                i += 1;
            }
            let actions = setup::run_setup(&agent, dry_run)?;
            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&actions).map_err(|e| e.to_string())?
                );
            } else if actions.is_empty() {
                println!(
                    "No supported agent directories detected. Pass --agent claude|antigravity|cursor|gemini|codex to configure one explicitly."
                );
            } else {
                for a in &actions {
                    println!("[{}] {} -> {}", a.agent, a.config_path, a.status);
                    if let Some(ref sp) = a.skill_path {
                        let verb = if dry_run {
                            "would install"
                        } else {
                            "installed"
                        };
                        println!("  {verb} SKILL.md -> {sp}");
                    }
                }
            }
            Ok(ExitCode::SUCCESS)
        }
        "completions" => {
            let mut shell: Option<Shell> = None;
            let mut out_path: Option<String> = None;
            let mut i = 0;
            while i < rest.len() {
                let (flag, inline) = split_flag_arg(&rest[i]);
                match flag {
                    "-h" | "--help" => {
                        reject_bool_value(flag, inline)?;
                        print_subcommand_help(cmd);
                        return Ok(ExitCode::SUCCESS);
                    }
                    "--out" => out_path = Some(take_val(rest, &mut i, inline, "--out")?),
                    other if other.starts_with('-') => {
                        return Err(format!("unknown option '{}' for completions", rest[i]));
                    }
                    pos if shell.is_none() => {
                        shell = Some(Shell::parse(pos)?);
                    }
                    other => {
                        return Err(format!("unexpected argument '{other}' for completions"));
                    }
                }
                i += 1;
            }
            let shell = shell.ok_or_else(|| {
                "completions requires a shell name: oa completions <bash|zsh|fish> [--out <FILE>]"
                    .to_string()
            })?;
            let script = generate_completions(shell);
            if let Some(file) = out_path {
                fs::write(&file, &script)
                    .map_err(|e| format!("failed to write completions to '{file}': {e}"))?;
                println!("Wrote {} completions to {file}", shell.name());
            } else {
                print!("{script}");
            }
            Ok(ExitCode::SUCCESS)
        }
        "man" => {
            let mut out_path: Option<String> = None;
            let mut i = 0;
            while i < rest.len() {
                let (flag, inline) = split_flag_arg(&rest[i]);
                match flag {
                    "-h" | "--help" => {
                        reject_bool_value(flag, inline)?;
                        print_subcommand_help(cmd);
                        return Ok(ExitCode::SUCCESS);
                    }
                    "-o" | "--out" => out_path = Some(take_val(rest, &mut i, inline, flag)?),
                    _ => return Err(format!("unknown option '{}' for man", rest[i])),
                }
                i += 1;
            }
            let page = generate_manpage();
            if let Some(file) = out_path {
                fs::write(&file, &page)
                    .map_err(|e| format!("failed to write manpage to '{file}': {e}"))?;
                println!("Wrote manpage to {file}");
            } else {
                print!("{page}");
            }
            Ok(ExitCode::SUCCESS)
        }
        "mcp" => {
            if let Some(arg) = rest.first() {
                let (flag, inline) = split_flag_arg(arg);
                match flag {
                    "-h" | "--help" => {
                        reject_bool_value(flag, inline)?;
                        print_subcommand_help(cmd);
                        return Ok(ExitCode::SUCCESS);
                    }
                    _ => return Err(format!("unknown option '{arg}' for mcp")),
                }
            }
            mcp::run_stdio_server()?;
            Ok(ExitCode::SUCCESS)
        }
        other => Err(format!("unknown command '{other}'. Run 'oa --help'.")),
    }
}

fn main() -> ExitCode {
    match run_cli() {
        Ok(code) => code,
        Err(msg) => {
            eprintln!("error: {msg}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flag_helpers_split_equals_and_reject_bool_values() {
        assert_eq!(split_flag_arg("--pairs=5"), ("--pairs", Some("5")));
        assert_eq!(
            split_flag_arg("--env=FOO=bar=baz"),
            ("--env", Some("FOO=bar=baz"))
        );
        assert_eq!(split_flag_arg("-a=echo hi"), ("-a", Some("echo hi")));
        assert_eq!(split_flag_arg("--"), ("--", None));
        assert_eq!(split_flag_arg("FOO=1 echo hi"), ("FOO=1 echo hi", None));
        assert_eq!(split_flag_arg("--json"), ("--json", None));

        assert!(reject_bool_value("--json", None).is_ok());
        let err = reject_bool_value("--json", Some("true")).unwrap_err();
        assert!(err.contains("does not accept a value"));

        let args = vec![
            "--pairs=5".to_string(),
            "--ignore-line".to_string(),
            "--help".to_string(),
        ];
        let mut idx = 0;
        let (f0, v0) = split_flag_arg(&args[idx]);
        assert_eq!(f0, "--pairs");
        assert_eq!(take_val(&args, &mut idx, v0, "--pairs").unwrap(), "5");
        assert_eq!(idx, 0);

        idx = 1;
        let (f1, v1) = split_flag_arg(&args[idx]);
        assert_eq!(f1, "--ignore-line");
        assert_eq!(
            take_val(&args, &mut idx, v1, "--ignore-line").unwrap(),
            "--help"
        );
        assert_eq!(idx, 2);
    }
}
