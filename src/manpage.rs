/// Generates a complete, groff-clean Unix `man(1)` roff manual page for `oa`.
pub fn generate_manpage() -> String {
    let version = env!("CARGO_PKG_VERSION");
    MANPAGE_TEMPLATE.replace("{{VERSION}}", version)
}

const MANPAGE_TEMPLATE: &str = r#".TH OA 1 "2027-01-01" "oa {{VERSION}}" "User Commands"
.SH NAME
oa \- Optimize Anything: cross-language profiling, equivalence-gated benchmarking, regression bisection, and MCP harness
.SH SYNOPSIS
.B oa
.I COMMAND
.RI [ OPTIONS ]
.br
.B oa
.B compare
.I CMD_A CMD_B
.RI [ CMD_C ... ]
.RI [ OPTIONS ]
.br
.B oa
.B snapshot\-diff
.I BASE_SNAPSHOT CAND_SNAPSHOT
.RI [ OPTIONS ]
.br
.B oa
.B snapshot\-info
.I SNAPSHOT_OR_DIR ...
.RI [ OPTIONS ]
.br
.B oa
.B trend
.I SNAPSHOT_OR_DIR ...
.RI [ OPTIONS ]
.br
.B oa
.B bisect
.B \-\-good
.I REF
.B \-\-bad
.I REF
.B \-\-bench
.I CMD
.RI [ OPTIONS ]
.br
.B oa
.B report
.RB [ \-\-format
.IR md|markdown|json|svg|html|csv|sarif ]
.RB [ \-\-theme
.IR dark|light ]
.RB [ \-\-out
.IR FILE ]
.SH DESCRIPTION
.B oa
is a cross-language performance and memory optimization harness for humans and coding agents.
It combines zero-setup hotspot profiling, Cheat Guard test and benchmark locking, SHA-256 behavioral equivalence verification, balanced interleaved A/B and round-robin matrix benchmarking, statistical git regression bisection, and a stdio JSON-RPC 2.0 MCP server.
.PP
All comparisons use detached temporary git worktrees so the user working tree and active branch are never modified during reference runs or bisection.
.SH COMMANDS
.TP
.B init \-\-bench \fICMD\fR [OPTIONS]
Initialize an optimization session in a git repository.
Locks tracked test, benchmark, and oracle files with Cheat Guard, snapshots
.B refs/oa/baseline
and
.B refs/oa/best
shadow worktrees, captures baseline timing and stdout/file SHA-256 hashes, and runs an initial hotspot profile.
Supports
.BR \-\-test ,
.BR \-\-build ,
.BR \-\-prepare ,
.BR \-\-cleanup ,
.BR \-\-profile\-cmd ,
.BR \-\-metric " (" wall|rss|pareto ),
.BR \-\-max\-rss\-regression ,
.BR \-\-max\-wall\-regression ,
.BR \-\-output\-file ,
.BR \-\-lock ,
.BR \-\-no\-auto\-lock ,
.BR \-\-ignore\-line ,
.BR \-\-oracle ,
.BR \-\-min\-speedup ,
.BR \-\-alpha ,
.BR \-\-warmup ,
.BR \-\-pairs ,
.BR \-\-pin\-core ,
.BR \-\-allow\-dirty ,
.BR \-\-path ,
and
.BR \-\-json .
.TP
.B discover [\-\-path \fIDIR\fR] [\-\-format \fItext|json|md|csv\fR] [\-\-markdown|\-\-md] [\-\-csv \fIFILE\fR] [\-o|\-\-out \fIFILE\fR] [\-\-json]
Scan a repository to infer programming languages, build systems (Cargo, CMake, Meson, Make, Go, Node, Python), test suites, and benchmark candidates.
.TP
.B benchgen [OPTIONS]
Synthesize and verify a deterministic benchmark harness when a repository does not yet have one.
Supports
.BR \-\-target\-ms ,
.BR \-\-out ,
.BR \-\-force ,
.BR \-\-skip\-verify ,
.BR \-\-path ,
and
.BR \-\-json .
.TP
.B run [OPTIONS]
Execute an autonomous optimization loop: discover or synthesize a benchmark, profile hotspots, invoke a coding agent
.RB ( \-\-agent
.IR claude|codex|gemini|opencode|cmd ),
evaluate with Cheat Guard and equivalence gates, and keep verified wins or revert regressions.
Supports
.BR \-\-max\-iters ,
.BR \-\-max\-stale ,
.BR \-\-dry\-run ,
.BR \-\-heap\-track ,
.BR \-\-prepare ,
.BR \-\-cleanup ,
.BR \-\-timeout ,
and standard benchmark/metric options.
.TP
.B profile [\fICMD\fR] [OPTIONS]
Profile an active session or any standalone command and classify the primary bottleneck.
Backends via
.B \-\-mode
include
.IR auto ,
.IR python ,
.IR node ,
.IR go ,
.IR perf ,
.IR sample ,
.IR native ,
and
.IR heaptrack .
Supports
.BR \-\-cmd ,
.BR \-\-heap\-track ,
.BR \-\-top ,
.BR \-\-diff\-from " (" baseline|best ),
.BR \-\-svg ,
.BR \-\-theme ,
.BR \-\-skip\-build ,
.BR \-\-timeout ,
.BR \-\-path ,
and
.BR \-\-json .
.TP
.B profile\-diff \fIBASE\fR \fICAND\fR [OPTIONS]
Compare two profile artifacts side-by-side (either
.B oa profile
JSON reports or standard collapsed/folded stack files) and compute per-function self or inclusive sample counts, share percentages, percentage-point deltas, and hotspot classifications
.RB ( regressed ,
.BR improved ,
.BR added ,
.BR removed ,
or
.BR unchanged ).
Supports
.BR \-\-top ,
.BR \-\-min\-delta ,
.BR \-\-inclusive ,
.BR \-\-format " (" text|json|md|markdown|csv|html ),
.BR \-\-csv ,
.BR \-\-theme " (" auto|dark|light ),
.BR \-o / \-\-out ,
and
.BR \-\-json .
.TP
.B evaluate [OPTIONS]
Evaluate the current working tree against
.B refs/oa/best
or
.B refs/oa/baseline
.RB ( \-\-against
.IR best|baseline ).
Enforces Cheat Guard locks, build command, test suite, behavioral equivalence check, and balanced interleaved A/B timing with Mann-Whitney U and 95% bootstrap CI.
Supports
.BR \-\-timeout
to abort hung builds, tests, or benchmark runs.
.TP
.B bench [OPTIONS]
Alias for
.BR evaluate .
.TP
.B checkpoint (\-\-keep | \-\-revert) \-\-hypothesis \fITEXT\fR [OPTIONS]
Record a verified optimization by advancing
.B refs/oa/best
and appending to
.BR \&.oa/ledger.jsonl ,
or revert the working tree cleanly to
.B refs/oa/best
and record a ruled-out dead end
.RB ( \-\-dead\-end ).
.B \-\-force
overrides a non-KEEP_RECOMMENDED verdict but never bypasses Cheat Guard.
.TP
.B verify [OPTIONS]
Run a fresh end-to-end verification of HEAD against
.B refs/oa/baseline
(default 15 interleaved pairs) suitable for CI and pull-request merge gates.
Supports
.BR \-\-format " (" text|json|md|markdown|csv|sarif|junit ),
.BR \-\-markdown ,
.BR \-\-no\-footer ,
.BR \-\-csv ,
.BR \-\-sarif ,
.BR \-\-junit ,
.BR \-o / \-\-out ,
.BR \-\-timeout
for per-run command bounds, and standard metric/threshold options.
Exits non-zero (code 2) if any gate fails.
.TP
.B status [\-\-path \fIDIR\fR] [\-\-json]
Inspect live session status, cumulative gain, Peak RSS delta, Cheat Guard lock health, dirty files vs best, and diff stat vs baseline.
.TP
.B ledger [OPTIONS]
Inspect or export the optimization experiment ledger, Pareto frontier IDs, cumulative speedup, and ruled-out dead ends.
Supports
.BR \-\-format " (" text|json|md|markdown|csv ),
.BR \-\-decision " (" all|keep|revert ),
.BR \-\-kept ,
.BR \-\-reverted ,
.BR \-\-pareto ,
.BR \-\-limit ,
.BR \-\-csv ,
.BR \-o / \-\-out ,
.BR \-\-path ,
and
.BR \-\-json .
.TP
.B report [OPTIONS]
Generate a session optimization report in Markdown
.RB ( md ,
.BR markdown ),
JSON
.RB ( json ),
dark or light SVG chart
.RB ( svg ),
self-contained offline HTML
.RB ( html ),
RFC 4180 CSV
.RB ( csv ),
SARIF 2.1.0 JSON
.RB ( sarif ),
or JUnit XML
.RB ( junit ).
Supports
.BR \-\-format ,
.BR \-\-theme " (" dark|light ),
.BR \-\-svg ,
.BR \-\-html ,
.BR \-\-csv ,
.BR \-\-sarif ,
.BR \-\-junit ,
.BR \-o / \-\-out ,
and
.BR \-\-path .
.TP
.B diff [\-\-format \fIpatch|json|stat\fR] [\-\-out \fIFILE\fR] [\-\-stat] [\-\-path \fIDIR\fR] [\-\-json]
Export the unified git diff between
.B refs/oa/baseline
and
.BR refs/oa/best .
.TP
.B clean [\-\-refs] [\-\-path \fIDIR\fR] [\-\-json]
Remove
.B \&.oa/
shadow worktrees and session files while leaving working tree edits intact.
Pass
.B \-\-refs
to also delete
.B refs/oa/*
git references.
.TP
.B compare \fICMD_A CMD_B\fR [\fICMD_C\fR ...] [OPTIONS]
Run a standalone balanced interleaved A/B comparison of two commands, a multi-candidate cyclic round-robin matrix across 3 or more commands, a git revision comparison
.RB ( \-\-git
.IR REV[..REV2]
.B \-\-bench
.IR CMD ),
a multi-revision git matrix
.RB ( \-\-git\-refs
.IR R1,R2,R3,...
.B \-\-bench
.IR CMD ),
a single-command portable baseline snapshot capture
.RB ( \-\-save\-snapshot
.IR FILE
.B \-\-
.IR CMD ),
or a candidate comparison against a saved baseline JSON snapshot
.RB ( \-\-baseline\-snapshot
.IR FILE
.B \-\-
.IR CMD ).
Supports
.BR \-\-matrix ,
.BR \-\-save\-snapshot ,
.BR \-\-baseline\-snapshot ,
.BR \-\-label ,
.BR \-\-build ,
.BR \-\-prepare ,
.BR \-\-cleanup ,
.BR \-\-copy ,
.BR \-\-env ,
.BR \-\-metric ,
.BR \-\-max\-rss\-regression ,
.BR \-\-max\-wall\-regression ,
.BR \-\-pairs ,
.BR \-\-warmup ,
.BR \-\-min\-speedup ,
.BR \-\-alpha ,
.BR \-\-pin\-core ,
.BR \-\-timeout ,
.BR \-\-check\-output ,
.BR \-\-heap\-track ,
.BR \-\-fail\-on\-regression ,
.BR \-\-format " (" text|\:json|\:md|\:markdown|\:csv|\:sarif|\:junit ),
.BR \-o / \-\-out ,
.BR \-\-markdown ,
.BR \-\-no\-footer ,
.BR \-\-svg ,
.BR \-\-diff\-svg ,
.BR \-\-html ,
.BR \-\-theme ,
.BR \-\-csv ,
.BR \-\-summary\-csv ,
.BR \-\-sarif ,
.BR \-\-junit ,
.BR \-\-path ,
and
.BR \-\-json .
.TP
.B snapshot\-diff \fIBASE_SNAPSHOT\fR \fICAND_SNAPSHOT\fR [OPTIONS]
Statistically compare two saved benchmark snapshot JSON files offline without executing any commands.
Reuses
.BR oa 's
Mann-Whitney U test, deterministic 95% bootstrap confidence intervals, Peak RSS delta, regression guardrails, and optional stdout SHA-256 verification.
Exits with code 0 by default, or code 2 when
.B \-\-fail\-on\-regression
is set and the candidate verdict is
.BR Slower .
Supports
.BR \-\-baseline ,
.BR \-\-candidate ,
.BR \-\-metric " (" wall|rss|pareto ),
.BR \-\-min\-speedup ,
.BR \-\-min\-effect\-pct ,
.BR \-\-max\-regression\-pct ,
.BR \-\-max\-wall\-regression ,
.BR \-\-max\-rss\-pct ,
.BR \-\-max\-rss\-regression ,
.BR \-\-alpha ,
.BR \-\-check\-output ,
.BR \-\-fail\-on\-regression ,
.BR \-\-format " (" text|\:json|\:md|\:markdown|\:html|\:junit|\:sarif|\:csv|\:svg ),
.BR \-\-html ,
.BR \-\-junit ,
.BR \-\-sarif ,
.BR \-\-csv ,
.BR \-\-svg ,
.BR \-\-theme " (" auto|dark|light ),
.BR \-\-no\-footer ,
.BR \-o / \-\-out ,
and
.BR \-\-json .
.TP
.B snapshot\-info \fISNAPSHOT_OR_DIR\fR ... [OPTIONS]
Inspect metadata, sample distributions (median, p95, IQR, CV%), Peak RSS, output SHA-256 hashes, host CPU details, and ISO-8601 timestamps across 1 or more saved benchmark snapshot JSON files (or directories of
.B \&.json
snapshots) offline without executing any commands.
Supports
.BR \-\-sort\-by " (" name|\:median|\:rss|\:timestamp|\:none ),
.BR \-\-sort ,
.BR \-\-format " (" text|\:json|\:md|\:markdown|\:csv ),
.BR \-\-csv ,
.BR \-o / \-\-out ,
and
.BR \-\-json .
.TP
.B suite [\fICONFIG\fR] [OPTIONS]
Run a declarative multi-benchmark suite from
.I CONFIG
(defaults to
.BR oa.toml ).
Supports a
.B [defaults]
table and repeatable
.B [[bench]]
entries with baseline commands or
.B baseline_snapshot
files, per-benchmark regression thresholds, output-equivalence checks, per-run
.B timeout_secs
guards, per-run
.B prepare
and
.B cleanup
hooks, and absolute
.B max_wall_ms
/
.B max_rss_kib
performance budgets.
Exits with code 0 when all gates pass or code 2 when any benchmark fails regression, budget, or output-equivalence checks.
Supports
.BR \-\-init ,
.BR \-\-force ,
.BR \-\-list ,
.BR \-\-config ,
.BR \-\-filter ,
.BR \-\-tag ,
.BR \-\-dry\-run ,
.BR \-\-fail\-fast ,
.BR \-\-summary ,
.BR \-\-timeout ,
.BR \-\-prepare ,
.BR \-\-cleanup ,
.BR \-\-save\-snapshots ,
.BR \-\-format " (" text|json|md|markdown|csv|html|sarif|junit ),
.BR \-\-csv ,
.BR \-\-html ,
.BR \-\-sarif ,
.BR \-\-junit ,
.BR \-\-theme " (" auto|dark|light ),
.BR \-o / \-\-out ,
and
.BR \-\-json .
.TP
.B trend \fISNAPSHOT_OR_DIR\fR ... [OPTIONS]
Analyze longitudinal wall-time and Peak RSS trends across 2 or more saved benchmark snapshot JSON files (or directories of
.B \&.json
snapshots).
Computes baseline-relative and step-to-step wall/RSS deltas with Mann-Whitney U p-values and 95% bootstrap confidence intervals, detects both step and cumulative regressions exceeding
.B \-\-threshold
percent, and exits with code 2 when
.B \-\-fail\-on\-regression
is set.
Supports
.BR \-\-sort " (" time|name|none ),
.BR \-\-metric " (" wall|rss|pareto ),
.BR \-\-threshold ,
.BR \-\-alpha ,
.BR \-\-fail\-on\-regression ,
.BR \-\-format " (" text|json|md|markdown|csv|html|sarif|junit ),
.BR \-\-csv ,
.BR \-\-html ,
.BR \-\-sarif ,
.BR \-\-junit ,
.BR \-\-theme " (" dark|light ),
.BR \-o / \-\-out ,
and
.BR \-\-json .
.TP
.B bisect \-\-good \fIREF\fR \-\-bad \fIREF\fR \-\-bench \fICMD\fR [OPTIONS]
Statistically bisect the first-parent commit range
.I good..bad
in O(log N) steps using two detached RAII shadow worktrees and interleaved good-vs-commit benchmarking.
Pinpoints the exact first commit introducing a statistically significant wall-time slowdown
.RB ( \-\-threshold
percent), peak RSS inflation
.RB ( \-\-max\-rss\-regression
percent), or stdout SHA-256 divergence
.RB ( \-\-check\-output ).
Supports
.BR \-\-build ,
.BR \-\-prepare ,
.BR \-\-cleanup ,
.BR \-\-runs ,
.BR \-\-warmup ,
.BR \-\-alpha ,
.BR \-\-pin\-core ,
.BR \-\-timeout ,
.BR \-\-copy ,
.BR \-\-env ,
.BR \-\-format " (" text|json|md|csv|html ),
.BR \-\-markdown
.IR FILE ,
.BR \-\-csv
.IR FILE ,
.BR \-\-html
.IR FILE ,
.BR \-\-theme ,
.BR \-o / \-\-out ,
.BR \-\-path ,
and
.BR \-\-json .
.TP
.B demo [\-\-json]
Run a self-contained demonstration in a temporary git repository showcasing Cheat Guard blocking, Equivalence Gate blocking, and a verified speedup.
.TP
.B doctor [\-\-format \fItext|json|md|csv\fR] [\-\-markdown|\-\-md] [\-\-csv \fIFILE\fR] [\-o|\-\-out \fIFILE\fR] [\-\-json]
Inspect local profilers (Python, Node, Go, perf, sample, pahole, C compiler), Peak RSS support, installed coding agent configurations, and host benchmarking stability (CPU scaling governor, turbo/boost state, load average, available memory headroom, and CI/virtualization markers).
.TP
.B setup [\-\-agent \fIall|claude|antigravity|cursor|gemini|codex\fR] [\-\-dry\-run] [\-\-json] [\-\-yes]
Register the
.B oa
MCP server and install
.B SKILL.md
for supported coding agents.
.TP
.B completions \fIbash|zsh|fish|powershell\fR [\-\-out \fIFILE\fR]
Generate a self-contained shell completion script for Bash, Zsh, Fish, or PowerShell.
.TP
.B man [\-o|\-\-out \fIFILE\fR]
Generate this Unix
.BR man (1)
roff manual page and write it to stdout or to
.IR FILE .
.TP
.B mcp
Run the stdio JSON-RPC 2.0 Model Context Protocol (MCP) server supporting both Content-Length and NDJSON framing (20 tools:
.IR oa_init ,
.IR oa_profile ,
.IR oa_evaluate ,
.IR oa_checkpoint ,
.IR oa_ledger ,
.IR oa_report ,
.IR oa_status ,
.IR oa_compare ,
.IR oa_compare_matrix ,
.IR oa_bisect ,
.IR oa_trend ,
.IR oa_snapshot_diff ,
.IR oa_profile_diff ,
.IR oa_suite ,
.IR oa_verify ,
.IR oa_diff ,
.IR oa_discover ,
.IR oa_benchgen ,
.IR oa_doctor ,
and
.IR oa_clean ).
.TP
.B help [\fICOMMAND\fR]
Print top-level or subcommand usage help.
.SH REPORT FORMATS
.B oa report \-\-format
supports seven output formats:
.TP
.B md, markdown
PR-ready GitHub-flavored Markdown with host metadata, equivalence SHA-256, summary table, experiment ledger, dead ends, and reproduction commands.
.TP
.B json
Pretty-printed JSON representation of the full experiment ledger and Pareto frontier.
.TP
.B svg
Self-contained dark or light SVG horizontal bar chart with XML-escaped labels and regression highlighting.
.TP
.B html
Self-contained offline dark or light HTML report with inline CSS, embedded inline SVG charts, KPI cards, and experiment or sample tables (zero external dependencies or CDNs).
.TP
.B csv
RFC 4180 quoted CSV exporting baseline and ledger runs with columns:
.IR id ,
.IR label ,
.IR commit ,
.IR wall_median_ms ,
.IR wall_iqr_ms ,
.IR peak_rss_kb ,
.IR wall_speedup ,
.IR rss_delta_pct ,
.IR p_value ,
.IR verdict ,
.IR equivalent ,
and
.IR stdout_sha256 .
.TP
.B sarif
SARIF 2.1.0 JSON report consumable by GitHub Code Scanning and CI quality gates.
Rule identifiers:
.RS
.TP
.B OA001
Statistically significant wall-time performance regression.
.TP
.B OA002
Peak RSS memory regression exceeding configured threshold or guardrail.
.TP
.B OA003
Behavioral equivalence check failure (stdout or output file SHA-256 mismatch).
.TP
.B OA004
Cheat Guard violation (locked test, benchmark, or oracle file modified or deleted).
.TP
.B OA005
Absolute wall-time or peak RSS performance budget exceeded in
.BR "oa suite" .
.RE
.TP
.B junit
Standards-compliant XML 1.0 JUnit report
.RB ( <testsuites> / <testsuite> / <testcase> )
consumable by GitHub Actions test reporters, GitLab CI, Jenkins, and Azure DevOps.
Also supported via
.B \-\-format junit
and
.B \-\-junit
.I FILE
across
.BR "oa compare" ,
.BR "oa snapshot\-diff" ,
.BR "oa suite" ,
and
.BR "oa trend" ,
recording speedup, RSS delta, 95% confidence interval, and Mann-Whitney p-value in
.B <properties>
and mapping gate failures to rule types
.BR OA001 .. OA005 .
.SH STATISTICAL METHODOLOGY
.IP \(bu 2
.B Balanced Interleaved A/B Pairs:
Reference (A) and candidate (B) commands alternate execution order (AB, BA, AB, BA, ...) on every pair to cancel host thermal drift, frequency scaling, and background noise.
.IP \(bu 2
.B Cyclic Round-Robin Matrix:
Multi-candidate comparisons across K candidates rotate execution order each round ([0,1,2], [1,2,0], [2,0,1], ...) so every candidate occupies every slot equally across each K-round block.
.IP \(bu 2
.B Non-Parametric Hypothesis Testing:
Two-sided Mann-Whitney U test with exact tie correction and continuity correction produces p-values without assuming Gaussian latency distributions.
.IP \(bu 2
.B Deterministic Bootstrap Confidence Intervals:
2,000 deterministic Xorshift64 resamples compute the 95% confidence interval for the paired median speedup ratio.
A change is accepted as
.B Faster
only when the 95% CI lower bound meets
.B \-\-min\-speedup
and
.IR p " <= " alpha ;
it is flagged
.B Slower
when the 95% CI upper bound falls at or below
.I 1 / min_speedup
and
.IR p " <= " alpha .
.IP \(bu 2
.B Joint Pareto Wall+RSS Guardrails:
Under
.BR "\-\-metric pareto" ,
improvements in either wall latency or peak RSS are accepted only when neither dimension regresses beyond its configured guardrail (default +5%).
.IP \(bu 2
.B Statistical Git Bisection:
Verifies the bad endpoint first (aborting in 1 step if no regression reproduces), then binary-searches the first-parent commit history in O(log N) interleaved evaluations without ever re-testing a commit.
.SH CHEAT GUARD INVARIANTS
.IP \(bu 2
Tracked test files, benchmark harnesses, and user-specified
.B \-\-lock
files are hashed with SHA-256 at
.B oa init
and persisted in
.BR \&.oa/locks.json .
.IP \(bu 2
Every
.B oa evaluate
and
.B oa checkpoint \-\-keep
re-verifies all locked files and refuses to proceed if any protected file was modified or deleted.
.IP \(bu 2
.B oa checkpoint \-\-keep
verifies that the current working-tree SHA-256 fingerprint exactly matches the fingerprint recorded during the last
.B oa evaluate
so edits cannot be slipped in after benchmarking.
.IP \(bu 2
Candidate stdout and configured
.B \-\-output\-file
paths must match the baseline SHA-256 hash (or pass an external
.B \-\-oracle
command) before timing results are accepted.
.SH EXIT CODES
.TP
.B 0
Command succeeded and all requested gates passed.
.TP
.B 1
CLI usage error, invalid option value, missing prerequisite, git failure, or benchmark process crash.
.TP
.B 2
Verification or regression gate failed:
.B oa verify
failed,
.B oa evaluate
hit CheatBlocked/BuildFail/TestsFail/EquivalenceFail, or
.B oa compare \-\-fail\-on\-regression
or
.B oa snapshot\-diff \-\-fail\-on\-regression
observed a statistically significant
.B Slower
verdict, or
.B oa trend \-\-fail\-on\-regression
detected a regression exceeding
.BR \-\-threshold .
.SH EXAMPLES
.PP
Compare two commands with Markdown, HTML, and SARIF output:
.PP
.nf
oa compare "python3 slow.py" "python3 fast.py" \-\-check\-output \-\-markdown \-\-html report.html \-\-sarif gate.sarif
.fi
.PP
Compare three git revisions in a balanced round-robin matrix:
.PP
.nf
oa compare \-\-git\-refs v1.0,v1.1,HEAD \-\-bench "cargo run \-\-release \-\- input.dat" \-\-html matrix.html
.fi
.PP
Save a portable baseline snapshot on main, gate a candidate against it, and plot longitudinal trends:
.PP
.nf
oa compare \-\-save\-snapshot snapshots/v1.json \-\-label v1.0 \-\- "python3 bench.py"
oa snapshot\-info snapshots/v1.json \-\-format md
oa compare \-\-baseline\-snapshot snapshots/v1.json \-\-check\-output \-\-fail\-on\-regression \-\- "python3 bench.py"
oa snapshot\-diff snapshots/v1.json snapshots/v2.json \-\-fail\-on\-regression \-\-format junit \-\-out diff.junit.xml
oa trend snapshots/ \-\-sort time \-\-threshold 5 \-\-fail\-on\-regression \-\-format html \-\-out trend.html
.fi
.PP
Bisect a regression between v1.0 and HEAD:
.PP
.nf
oa bisect \-\-good v1.0 \-\-bad HEAD \-\-bench "python3 bench.py" \-\-threshold 5 \-\-html bisect.html
.fi
.PP
Export session reports in HTML, CSV, or SARIF 2.1.0:
.PP
.nf
oa report \-\-format html \-\-theme light \-\-out report.html
oa report \-\-format csv \-\-out ledger.csv
oa report \-\-format sarif \-\-out oa.sarif
.fi
.PP
Preview the manual page directly:
.PP
.nf
oa man | man \-l \-
.fi
.SH FILES
.TP
.B \&.oa/config.json
Session configuration, host metadata, metric thresholds, and baseline/best commits.
.TP
.B \&.oa/locks.json
Cheat Guard SHA-256 manifest of locked test, benchmark, and oracle files.
.TP
.B \&.oa/baseline.json
Baseline timing distribution, Peak RSS, and output SHA-256 snapshot.
.TP
.B \&.oa/ledger.jsonl
Append-only experiment ledger of kept optimizations and reverted dead ends.
.TP
.B \&.oa/worktrees/
Detached shadow git worktrees for baseline and best references.
.SH SEE ALSO
.BR git (1),
.BR perf (1),
.BR groff (1)
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manpage_documents_all_subcommands_formats_methodology_and_exit_codes() {
        let page = generate_manpage();
        assert!(page.starts_with(".TH OA 1 "));
        assert!(page.contains(&format!("oa {}", env!("CARGO_PKG_VERSION"))));
        assert!(
            !page.contains('\u{2014}'),
            "manpage must not contain Unicode em dashes"
        );

        for section in [
            ".SH NAME",
            ".SH SYNOPSIS",
            ".SH DESCRIPTION",
            ".SH COMMANDS",
            ".SH REPORT FORMATS",
            ".SH STATISTICAL METHODOLOGY",
            ".SH CHEAT GUARD INVARIANTS",
            ".SH EXIT CODES",
            ".SH EXAMPLES",
            ".SH FILES",
            ".SH SEE ALSO",
        ] {
            assert!(page.contains(section), "manpage missing section {section}");
        }

        for cmd in [
            "init",
            "discover",
            "benchgen",
            "run",
            "profile",
            "evaluate",
            "bench",
            "checkpoint",
            "verify",
            "status",
            "ledger",
            "report",
            "diff",
            "clean",
            "compare",
            "suite",
            "trend",
            "bisect",
            "demo",
            "doctor",
            "setup",
            "completions",
            "man",
            "mcp",
            "help",
        ] {
            assert!(page.contains(cmd), "manpage missing subcommand '{cmd}'");
        }

        for item in [
            "markdown",
            "json",
            "svg",
            "html",
            "csv",
            "sarif",
            "OA001",
            "OA002",
            "OA003",
            "OA004",
            "OA005",
            "Mann-Whitney U",
            "bootstrap",
            "Pareto",
            "Cheat Guard",
            "save\\-snapshot",
            "baseline\\-snapshot",
            "\\-\\-sort",
            "oa_compare_matrix",
            "oa_bisect",
            "oa_trend",
            "oa_snapshot_diff",
            "oa_profile_diff",
            "oa_suite",
            "snapshot\\-diff",
            "snapshot\\-info",
            "\\-\\-max\\-regression\\-pct",
            "profile\\-diff",
            "\\-\\-min\\-delta",
            "\\-\\-inclusive",
            "\\-\\-init",
            "powershell",
            "junit",
            "\\-\\-junit",
            "\\-\\-matrix",
            "\\-\\-summary",
            "\\-\\-summary\\-csv",
            "\\-\\-sort\\-by",
            "\\-\\-list",
            "\\-\\-timeout",
            "timeout_secs",
            "\\-\\-prepare",
            "\\-\\-cleanup",
        ] {
            assert!(page.contains(item), "manpage missing '{item}'");
        }
    }

    #[cfg(unix)]
    #[test]
    fn manpage_passes_groff_lint_with_zero_warnings() {
        use std::io::Write;
        use std::process::{Command, Stdio};

        if !crate::runner::command_exists("groff") {
            return;
        }
        let page = generate_manpage();
        let mut child = Command::new("groff")
            .args(["-Tutf8", "-man", "-ww", "-z"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn groff");
        child
            .stdin
            .take()
            .expect("groff stdin")
            .write_all(page.as_bytes())
            .expect("write manpage to groff");
        let out = child.wait_with_output().expect("wait for groff");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            out.status.success(),
            "groff failed (exit {:?}): {stderr}",
            out.status.code()
        );
        assert!(
            stderr.trim().is_empty(),
            "groff emitted warnings:\n{stderr}"
        );
    }
}
