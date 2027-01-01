/// Target shell for CLI completion script generation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shell {
    Bash,
    Zsh,
    Fish,
    PowerShell,
}

impl Shell {
    /// Parses a shell name (`bash`, `zsh`, `fish`, or `powershell`/`pwsh`, case-insensitive).
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "bash" => Ok(Self::Bash),
            "zsh" => Ok(Self::Zsh),
            "fish" => Ok(Self::Fish),
            "powershell" | "pwsh" => Ok(Self::PowerShell),
            other => Err(format!(
                "unsupported shell '{other}': expected bash, zsh, fish, or powershell"
            )),
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Bash => "bash",
            Self::Zsh => "zsh",
            Self::Fish => "fish",
            Self::PowerShell => "powershell",
        }
    }
}

/// Generates a self-contained shell completion script for `oa`.
pub fn generate_completions(shell: Shell) -> String {
    match shell {
        Shell::Bash => BASH_COMPLETIONS.to_string(),
        Shell::Zsh => ZSH_COMPLETIONS.to_string(),
        Shell::Fish => FISH_COMPLETIONS.to_string(),
        Shell::PowerShell => POWERSHELL_COMPLETIONS.to_string(),
    }
}

const BASH_COMPLETIONS: &str = r#"# Bash completion for oa (Optimize Anything)
# Load with: eval "$(oa completions bash)"

_oa_completions() {
    local cur prev cmd flag val
    cur="${COMP_WORDS[COMP_CWORD]}"
    prev=""
    if [ "${COMP_CWORD}" -gt 0 ]; then
        prev="${COMP_WORDS[COMP_CWORD-1]}"
    fi

    local subcommands="init discover benchgen run profile profile-diff evaluate bench checkpoint verify status ledger report diff clean compare snapshot-diff snapshot-info suite trend bisect demo doctor setup completions man mcp help"

    if [ "${COMP_CWORD}" -eq 1 ]; then
        COMPREPLY=( $(compgen -W "${subcommands} --help --version" -- "${cur}") )
        return 0
    fi

    cmd="${COMP_WORDS[1]}"

    # Support --flag=value completions cleanly.
    if [[ "${cur}" == --*=* ]]; then
        flag="${cur%%=*}"
        val="${cur#*=}"
        local choices=""
        case "${flag}" in
            --metric) choices="wall rss pareto" ;;
            --mode) choices="auto python node go perf sample native heaptrack" ;;
            --theme) choices="auto dark light" ;;
            --against) choices="best baseline" ;;
            --diff-from) choices="baseline best" ;;
            --sort)
                case "${cmd}" in
                    snapshot-info) choices="name median rss timestamp none" ;;
                    *) choices="time name none" ;;
                esac
                ;;
            --sort-by) choices="name median rss timestamp none" ;;
            --format)
                case "${cmd}" in
                    report) choices="md markdown json svg html csv sarif junit" ;;
                    compare) choices="text json md markdown csv sarif junit" ;;
                    snapshot-diff) choices="text json md markdown html junit sarif csv svg" ;;
                    snapshot-info) choices="text json md markdown csv" ;;
                    suite) choices="text json md markdown csv html sarif junit" ;;
                    trend) choices="text json md markdown csv html sarif junit" ;;
                    profile-diff) choices="text json md markdown csv html" ;;
                    discover|doctor) choices="text json md markdown csv" ;;
                    diff) choices="patch json stat" ;;
                esac
                ;;
            --agent)
                case "${cmd}" in
                    setup) choices="all claude antigravity cursor gemini codex" ;;
                    run) choices="claude codex gemini opencode cmd" ;;
                esac
                ;;
            --path|--save-snapshots)
                COMPREPLY=( $(compgen -d -P "${flag}=" -- "${val}") )
                return 0
                ;;
            --config|--out|--patch|--svg|--diff-svg|--html|--csv|--summary-csv|--sarif|--junit|--output-file|--lock|--copy|--save-snapshot|--baseline-snapshot|--baseline|--candidate)
                COMPREPLY=( $(compgen -f -P "${flag}=" -- "${val}") )
                return 0
                ;;
            --markdown)
                if [ "${cmd}" = "bisect" ]; then
                    COMPREPLY=( $(compgen -f -P "${flag}=" -- "${val}") )
                    return 0
                fi
                ;;
        esac
        if [ -n "${choices}" ]; then
            COMPREPLY=( $(compgen -W "${choices}" -P "${flag}=" -- "${val}") )
            return 0
        fi
    fi

    # Space-separated flag value completions.
    case "${prev}" in
        --metric)
            COMPREPLY=( $(compgen -W "wall rss pareto" -- "${cur}") )
            return 0
            ;;
        --mode)
            COMPREPLY=( $(compgen -W "auto python node go perf sample native heaptrack" -- "${cur}") )
            return 0
            ;;
        --theme)
            COMPREPLY=( $(compgen -W "auto dark light" -- "${cur}") )
            return 0
            ;;
        --against)
            COMPREPLY=( $(compgen -W "best baseline" -- "${cur}") )
            return 0
            ;;
        --diff-from)
            COMPREPLY=( $(compgen -W "baseline best" -- "${cur}") )
            return 0
            ;;
        --sort)
            case "${cmd}" in
                snapshot-info) COMPREPLY=( $(compgen -W "name median rss timestamp none" -- "${cur}") ) ;;
                *) COMPREPLY=( $(compgen -W "time name none" -- "${cur}") ) ;;
            esac
            return 0
            ;;
        --sort-by)
            COMPREPLY=( $(compgen -W "name median rss timestamp none" -- "${cur}") )
            return 0
            ;;
        --format)
            case "${cmd}" in
                report) COMPREPLY=( $(compgen -W "md markdown json svg html csv sarif junit" -- "${cur}") ) ;;
                compare) COMPREPLY=( $(compgen -W "text json md markdown csv sarif junit" -- "${cur}") ) ;;
                snapshot-diff) COMPREPLY=( $(compgen -W "text json md markdown html junit sarif csv svg" -- "${cur}") ) ;;
                snapshot-info) COMPREPLY=( $(compgen -W "text json md markdown csv" -- "${cur}") ) ;;
                suite) COMPREPLY=( $(compgen -W "text json md markdown csv html sarif junit" -- "${cur}") ) ;;
                trend) COMPREPLY=( $(compgen -W "text json md markdown csv html sarif junit" -- "${cur}") ) ;;
                bisect) COMPREPLY=( $(compgen -W "text json md markdown csv html" -- "${cur}") ) ;;
                profile-diff) COMPREPLY=( $(compgen -W "text json md markdown csv html" -- "${cur}") ) ;;
                discover|doctor) COMPREPLY=( $(compgen -W "text json md markdown csv" -- "${cur}") ) ;;
                diff) COMPREPLY=( $(compgen -W "patch json stat" -- "${cur}") ) ;;
            esac
            return 0
            ;;
        --agent)
            case "${cmd}" in
                setup) COMPREPLY=( $(compgen -W "all claude antigravity cursor gemini codex" -- "${cur}") ) ;;
                run) COMPREPLY=( $(compgen -W "claude codex gemini opencode cmd" -- "${cur}") ) ;;
            esac
            return 0
            ;;
        --path|--save-snapshots)
            COMPREPLY=( $(compgen -d -- "${cur}") )
            return 0
            ;;
        -o|--config|--out|--patch|--svg|--diff-svg|--html|--csv|--summary-csv|--sarif|--junit|--output-file|--lock|--copy|--save-snapshot|--baseline-snapshot|--baseline|--candidate)
            COMPREPLY=( $(compgen -f -- "${cur}") )
            return 0
            ;;
        --markdown)
            if [ "${cmd}" = "bisect" ]; then
                COMPREPLY=( $(compgen -f -- "${cur}") )
                return 0
            fi
            ;;
    esac

    case "${cmd}" in
        init)
            COMPREPLY=( $(compgen -W "--bench --test --build --prepare --cleanup --profile-cmd --metric --max-rss-regression --max-wall-regression --output-file --lock --no-auto-lock --ignore-line --oracle --min-speedup --alpha --warmup --pairs --pin-core --allow-dirty --path --json --help" -- "${cur}") )
            ;;
        profile)
            COMPREPLY=( $(compgen -W "--cmd --mode --heap-track --top --diff-from --svg --theme --skip-build --timeout --path --json --help" -- "${cur}") )
            ;;
        profile-diff)
            if [[ "${cur}" == -* ]]; then
                COMPREPLY=( $(compgen -W "--top --min-delta --inclusive --format --csv --theme -o --out --json --help" -- "${cur}") )
            else
                COMPREPLY=( $(compgen -f -- "${cur}") )
            fi
            ;;
        evaluate|bench)
            COMPREPLY=( $(compgen -W "--against --metric --max-rss-regression --max-wall-regression --pairs --warmup --min-speedup --alpha --timeout --path --json --help" -- "${cur}") )
            ;;
        checkpoint)
            COMPREPLY=( $(compgen -W "--keep --revert --hypothesis --dead-end --force --path --json --help" -- "${cur}") )
            ;;
        ledger)
            COMPREPLY=( $(compgen -W "--format --decision --kept --reverted --pareto --limit --csv -o --out --path --json --help" -- "${cur}") )
            ;;
        report)
            COMPREPLY=( $(compgen -W "--format --theme --svg --html --csv --sarif --junit -o --out --path --help" -- "${cur}") )
            ;;
        diff)
            COMPREPLY=( $(compgen -W "--format --out --patch --stat --path --json --help" -- "${cur}") )
            ;;
        clean)
            COMPREPLY=( $(compgen -W "--refs --path --json --help" -- "${cur}") )
            ;;
        discover)
            COMPREPLY=( $(compgen -W "--path --format --markdown --md --csv -o --out --json --help" -- "${cur}") )
            ;;
        benchgen)
            COMPREPLY=( $(compgen -W "--target-ms --out --force --skip-verify --path --json --help" -- "${cur}") )
            ;;
        run)
            COMPREPLY=( $(compgen -W "--agent --agent-cmd --bench --test --build --prepare --cleanup --profile-cmd --heap-track --metric --max-rss-regression --max-wall-regression --max-iters --max-stale --pairs --warmup --min-speedup --alpha --pin-core --timeout --allow-dirty --dry-run --path --json --help" -- "${cur}") )
            ;;
        verify)
            COMPREPLY=( $(compgen -W "--metric --max-rss-regression --max-wall-regression --pairs --warmup --min-speedup --alpha --timeout --format --markdown --md --no-footer --csv --sarif --junit -o --out --path --json --help" -- "${cur}") )
            ;;
        status)
            COMPREPLY=( $(compgen -W "--path --json --help" -- "${cur}") )
            ;;
        compare)
            COMPREPLY=( $(compgen -W "-a --a --cmd-a -b --b --cmd-b --matrix --git --git-refs --save-snapshot --baseline-snapshot --label --bench --build --prepare --cleanup --copy --env --metric --max-rss-regression --max-wall-regression --pairs --warmup --min-speedup --alpha --pin-core --timeout --check-output --heap-track --fail-on-regression --format -o --out --markdown --md --no-footer --svg --diff-svg --html --theme --csv --summary-csv --sarif --junit --path --json --help" -- "${cur}") )
            ;;
        snapshot-diff)
            if [[ "${cur}" == -* ]]; then
                COMPREPLY=( $(compgen -W "--baseline --candidate --metric --min-speedup --min-effect-pct --max-regression-pct --max-wall-regression --max-rss-pct --max-rss-regression --alpha --check-output --fail-on-regression --format --html --junit --sarif --csv --svg --theme --no-footer -o --out --json --help" -- "${cur}") )
            else
                COMPREPLY=( $(compgen -f -- "${cur}") )
            fi
            ;;
        snapshot-info)
            if [[ "${cur}" == -* ]]; then
                COMPREPLY=( $(compgen -W "--sort-by --sort --format --csv -o --out --json --help" -- "${cur}") )
            else
                COMPREPLY=( $(compgen -f -- "${cur}") )
            fi
            ;;
        suite)
            if [[ "${cur}" == -* ]]; then
                COMPREPLY=( $(compgen -W "--init --force --list --config --filter --tag --dry-run --fail-fast --summary --timeout --prepare --cleanup --save-snapshots --format --csv --html --sarif --junit --theme -o --out --json --help" -- "${cur}") )
            else
                COMPREPLY=( $(compgen -f -- "${cur}") )
            fi
            ;;
        trend)
            if [[ "${cur}" == -* ]]; then
                COMPREPLY=( $(compgen -W "--sort --metric --threshold --alpha --fail-on-regression --format --csv --html --sarif --junit --theme -o --out --json --help" -- "${cur}") )
            else
                COMPREPLY=( $(compgen -f -- "${cur}") )
            fi
            ;;
        bisect)
            COMPREPLY=( $(compgen -W "--good --bad --bench --build --prepare --cleanup --runs --warmup --threshold --alpha --max-rss-regression --check-output --pin-core --timeout --copy --env --format --markdown --csv --html --theme -o --out --path --json --help" -- "${cur}") )
            ;;
        demo)
            COMPREPLY=( $(compgen -W "--json --help" -- "${cur}") )
            ;;
        doctor)
            COMPREPLY=( $(compgen -W "--format --markdown --md --csv -o --out --json --help" -- "${cur}") )
            ;;
        setup)
            COMPREPLY=( $(compgen -W "--agent --dry-run --json --yes --help" -- "${cur}") )
            ;;
        completions)
            COMPREPLY=( $(compgen -W "bash zsh fish powershell --out --help" -- "${cur}") )
            ;;
        man)
            COMPREPLY=( $(compgen -W "-o --out --help" -- "${cur}") )
            ;;
        mcp)
            COMPREPLY=( $(compgen -W "--help" -- "${cur}") )
            ;;
        help)
            COMPREPLY=( $(compgen -W "${subcommands}" -- "${cur}") )
            ;;
    esac
}

complete -F _oa_completions oa
"#;

const ZSH_COMPLETIONS: &str = r#"#compdef oa
# Zsh completion for oa (Optimize Anything)
# Load with: source <(oa completions zsh)

_oa() {
    local -a commands
    commands=(
        'init:Initialize an optimization session'
        'discover:Scan repo for languages, build/test commands, and benchmark candidates'
        'benchgen:Synthesize and verify a deterministic benchmark harness'
        'run:Autonomous profile -> edit -> evaluate -> keep/revert loop'
        'profile:Profile current code and classify bottleneck'
        'profile-diff:Compare two profile artifacts side-by-side'
        'evaluate:Run Cheat Guard, tests, equivalence check, and interleaved A/B benchmark'
        'bench:Alias for evaluate'
        'checkpoint:Keep a verified optimization or revert to best'
        'verify:Fresh end-to-end verification of HEAD vs baseline'
        'status:Inspect live session health, locks, and cumulative gain'
        'ledger:Inspect experiment ledger, Pareto frontier, and dead ends'
        'report:Generate Markdown, JSON, HTML, CSV, SARIF 2.1.0, or dark/light SVG report'
        'diff:Export unified patch between baseline and best'
        'clean:Remove .oa/ shadow worktrees and session state'
        'compare:Standalone interleaved A/B, snapshot, or matrix comparison of commands or git revisions'
        'snapshot-diff:Offline statistical diff of two saved benchmark JSON snapshots'
        'snapshot-info:Inspect metadata and statistics of 1+ saved benchmark JSON snapshots'
        'suite:Run a declarative multi-benchmark suite and budgets from oa.toml'
        'trend:Analyze longitudinal performance and RSS trends across saved benchmark snapshots'
        'bisect:Statistically bisect a git commit range to find the first regression'
        'demo:Run a self-contained live demo'
        'doctor:Inspect local profilers, RSS support, and agent configs'
        'setup:Register oa MCP server and SKILL.md for supported coding agents'
        'completions:Generate bash, zsh, fish, or powershell shell completions'
        'man:Generate a Unix man(1) roff manual page'
        'mcp:Run the stdio JSON-RPC 2.0 MCP server'
        'help:Print top-level or subcommand help'
    )

    if (( CURRENT == 2 )); then
        _describe -t commands 'oa command' commands
        return
    fi

    local cmd="${words[2]}"
    shift words
    (( CURRENT-- ))

    case "${cmd}" in
        init)
            _arguments \
                '--bench=[Benchmark command to optimize]:command:' \
                '--test=[Test suite command]:command:' \
                '--build=[Build command]:command:' \
                '--prepare=[Shell command run before each warmup and timed run]:command:' \
                '--cleanup=[Shell command run after each warmup and timed run]:command:' \
                '--profile-cmd=[Profiler command]:command:' \
                '--metric=[Primary metric]:metric:(wall rss pareto)' \
                '--max-rss-regression=[Max RSS ratio vs reference]:ratio:' \
                '--max-wall-regression=[Max wall ratio vs reference]:ratio:' \
                '*--output-file=[Output file to SHA-256 check]:file:_files' \
                '*--lock=[Extra Cheat Guard locked file]:file:_files' \
                '--no-auto-lock[Disable automatic locking of tracked test/bench files]' \
                '*--ignore-line=[Ignore lines containing substring]:substring:' \
                '--oracle=[External equivalence oracle command]:command:' \
                '--min-speedup=[Minimum 95% CI lower bound]:ratio:' \
                '--alpha=[Mann-Whitney U alpha threshold]:alpha:' \
                '--warmup=[Warmup runs/pairs]:count:' \
                '--pairs=[Interleaved A/B pairs]:count:' \
                '--pin-core=[Pin benchmark runs to Linux CPU core]:core:' \
                '--allow-dirty[Allow starting on a dirty working tree]' \
                '--path=[Target repository directory]:directory:_directories' \
                '--json[Emit raw JSON output]' \
                '(-h --help)'{-h,--help}'[Show help]'
            ;;
        profile)
            _arguments \
                '--cmd=[Standalone command to profile]:command:' \
                '--mode=[Profiler backend]:mode:(auto python node go perf sample native heaptrack)' \
                '--heap-track[Attach Linux native LD_PRELOAD peak-live heap interposer]' \
                '--top=[Max hotspots]:count:' \
                '--diff-from=[Compare hotspot self-time against reference]:ref:(baseline best)' \
                '--svg=[Write diverging hotspot diff SVG]:file:_files' \
                '--theme=[SVG color theme]:theme:(dark light)' \
                '--skip-build[Skip build_cmd before profiling]' \
                '--timeout=[Per-run command timeout in seconds (e.g. 30, 500ms)]:secs:' \
                '--path=[Target repository directory]:directory:_directories' \
                '--json[Emit raw JSON output]' \
                '(-h --help)'{-h,--help}'[Show help]'
            ;;
        evaluate|bench)
            _arguments \
                '--against=[Reference worktree]:ref:(best baseline)' \
                '--metric=[Override metric]:metric:(wall rss pareto)' \
                '--max-rss-regression=[Max RSS ratio vs reference]:ratio:' \
                '--max-wall-regression=[Max wall ratio vs reference]:ratio:' \
                '--pairs=[Interleaved A/B pairs]:count:' \
                '--warmup=[Warmup pairs]:count:' \
                '--min-speedup=[Minimum 95% CI lower bound]:ratio:' \
                '--alpha=[Mann-Whitney U alpha threshold]:alpha:' \
                '--timeout=[Per-run command timeout in seconds (e.g. 30, 500ms)]:secs:' \
                '--path=[Target repository directory]:directory:_directories' \
                '--json[Emit raw JSON output]' \
                '(-h --help)'{-h,--help}'[Show help]'
            ;;
        checkpoint)
            _arguments \
                '--keep[Keep verified working tree as refs/oa/best]' \
                '--revert[Revert working tree to refs/oa/best]' \
                '--hypothesis=[Short description of change]:text:' \
                '--dead-end=[Reason reverted experiment failed]:text:' \
                '--force[Override non-KEEP_RECOMMENDED verdict]' \
                '--path=[Target repository directory]:directory:_directories' \
                '--json[Emit raw JSON output]' \
                '(-h --help)'{-h,--help}'[Show help]'
            ;;
        ledger)
            _arguments \
                '--format=[Output format]:format:(text json md markdown csv)' \
                '--decision=[Filter by checkpoint action]:decision:(all keep revert)' \
                '--kept[Shortcut for --decision keep]' \
                '--reverted[Shortcut for --decision revert]' \
                '--pareto[Keep only Pareto-frontier experiments]' \
                '--limit=[Maximum entries]:count:' \
                '--csv=[Write RFC 4180 CSV ledger to file]:file:_files' \
                '(-o --out)'{-o,--out}'=[Write output to file]:file:_files' \
                '--path=[Target repository directory]:directory:_directories' \
                '--json[Shortcut for --format json]' \
                '(-h --help)'{-h,--help}'[Show help]'
            ;;
        status)
            _arguments \
                '--path=[Target repository directory]:directory:_directories' \
                '--json[Emit raw JSON output]' \
                '(-h --help)'{-h,--help}'[Show help]'
            ;;
        discover)
            _arguments \
                '--path=[Target repository directory]:directory:_directories' \
                '--format=[Output format]:format:(text json md markdown csv)' \
                '--markdown[Shortcut for --format markdown]' \
                '--md[Shortcut for --format markdown]' \
                '--csv=[Write RFC 4180 CSV candidate summary to file]:file:_files' \
                '(-o --out)'{-o,--out}'=[Write output to file]:file:_files' \
                '--json[Emit raw JSON output]' \
                '(-h --help)'{-h,--help}'[Show help]'
            ;;
        report)
            _arguments \
                '--format=[Output format]:format:(md markdown json svg html csv sarif junit)' \
                '--theme=[Color theme]:theme:(dark light)' \
                '--svg=[Write SVG report to file]:file:_files' \
                '--html=[Write HTML report to file]:file:_files' \
                '--csv=[Write CSV report to file]:file:_files' \
                '--sarif=[Write SARIF 2.1.0 report to file]:file:_files' \
                '--junit=[Write JUnit XML report to file]:file:_files' \
                '(-o --out)'{-o,--out}'=[Write report to file]:file:_files' \
                '--path=[Target repository directory]:directory:_directories' \
                '(-h --help)'{-h,--help}'[Show help]'
            ;;
        diff)
            _arguments \
                '--format=[Output format]:format:(patch json stat)' \
                '--out=[Write patch to file]:file:_files' \
                '--patch=[Write patch to file]:file:_files' \
                '--stat[Emit diffstat only]' \
                '--path=[Target repository directory]:directory:_directories' \
                '--json[Emit raw JSON output]' \
                '(-h --help)'{-h,--help}'[Show help]'
            ;;
        clean)
            _arguments \
                '--refs[Also delete refs/oa/* git references]' \
                '--path=[Target repository directory]:directory:_directories' \
                '--json[Emit raw JSON output]' \
                '(-h --help)'{-h,--help}'[Show help]'
            ;;
        benchgen)
            _arguments \
                '--target-ms=[Target workload duration in ms]:ms:' \
                '--out=[Relative output path for generated harness]:file:_files' \
                '--force[Generate even if a benchmark already exists]' \
                '--skip-verify[Skip 3-run SHA-256 determinism verification]' \
                '--path=[Target repository directory]:directory:_directories' \
                '--json[Emit raw JSON output]' \
                '(-h --help)'{-h,--help}'[Show help]'
            ;;
        run)
            _arguments \
                '--agent=[Agent CLI adapter]:agent:(claude codex gemini opencode cmd)' \
                '--agent-cmd=[Custom agent command]:command:' \
                '--bench=[Benchmark command]:command:' \
                '--test=[Test suite command]:command:' \
                '--build=[Build command]:command:' \
                '--prepare=[Shell command run before each warmup and timed run]:command:' \
                '--cleanup=[Shell command run after each warmup and timed run]:command:' \
                '--profile-cmd=[Profiler command]:command:' \
                '--heap-track[Attach Linux native LD_PRELOAD heap tracker]' \
                '--metric=[Objective metric]:metric:(wall rss pareto)' \
                '--max-rss-regression=[Max RSS ratio vs reference]:ratio:' \
                '--max-wall-regression=[Max wall ratio vs reference]:ratio:' \
                '--max-iters=[Maximum iterations]:count:' \
                '--max-stale=[Stop after N consecutive non-kept iterations]:count:' \
                '--pairs=[Interleaved A/B pairs]:count:' \
                '--warmup=[Warmup pairs]:count:' \
                '--min-speedup=[Minimum 95% CI lower bound]:ratio:' \
                '--alpha=[Mann-Whitney U alpha threshold]:alpha:' \
                '--pin-core=[Pin benchmark runs to Linux CPU core]:core:' \
                '--timeout=[Per-run command timeout in seconds (e.g. 30, 500ms)]:secs:' \
                '--allow-dirty[Allow starting on a dirty working tree]' \
                '--dry-run[Write iteration 1 prompt without invoking agent]' \
                '--path=[Target repository directory]:directory:_directories' \
                '--json[Emit raw JSON output]' \
                '(-h --help)'{-h,--help}'[Show help]'
            ;;
        verify)
            _arguments \
                '--metric=[Override metric]:metric:(wall rss pareto)' \
                '--max-rss-regression=[Max RSS ratio vs reference]:ratio:' \
                '--max-wall-regression=[Max wall ratio vs reference]:ratio:' \
                '--pairs=[Interleaved A/B pairs]:count:' \
                '--warmup=[Warmup pairs]:count:' \
                '--min-speedup=[Minimum 95% CI lower bound]:ratio:' \
                '--alpha=[Mann-Whitney U alpha threshold]:alpha:' \
                '--timeout=[Per-run command timeout in seconds (e.g. 30, 500ms)]:secs:' \
                '--format=[Output format]:format:(text json md markdown csv sarif junit)' \
                '--markdown[Shorthand for --format md]' \
                '--md[Shorthand for --format md]' \
                '--no-footer[Omit attribution footer from Markdown output]' \
                '--csv=[Write RFC 4180 CSV summary to file]:file:_files' \
                '--sarif=[Write SARIF 2.1.0 report to file]:file:_files' \
                '--junit=[Write JUnit XML report to file]:file:_files' \
                '(-o --out)'{-o,--out}'=[Write formatted output to file]:file:_files' \
                '--path=[Target repository directory]:directory:_directories' \
                '--json[Shorthand for --format json]' \
                '(-h --help)'{-h,--help}'[Show help]'
            ;;
        compare)
            _arguments \
                '(-a --a --cmd-a)'{-a,--a,--cmd-a}'=[Command A]:command:' \
                '(-b --b --cmd-b)'{-b,--b,--cmd-b}'=[Command B]:command:' \
                '--matrix[Force balanced multi-candidate matrix mode]' \
                '--git=[Compare git revision or range]:rev:' \
                '--git-refs=[Compare 2+ comma-separated git revisions]:refs:' \
                '--save-snapshot=[Save baseline or single-command distribution snapshot]:file:_files' \
                '--baseline-snapshot=[Compare candidate against saved baseline snapshot]:file:_files' \
                '--label=[Label for saved snapshot or candidate]:label:' \
                '--bench=[Benchmark command for --git / --git-refs / snapshot]:command:' \
                '--build=[Build command per worktree]:command:' \
                '--prepare=[Shell command run before each warmup and timed run]:command:' \
                '--cleanup=[Shell command run after each warmup and timed run]:command:' \
                '*--copy=[Copy untracked file into detached worktrees]:file:_files' \
                '*--env=[Set environment variable KEY=VAL]:env:' \
                '--metric=[Metric to compare]:metric:(wall rss pareto)' \
                '--max-rss-regression=[Max RSS ratio vs reference]:ratio:' \
                '--max-wall-regression=[Max wall ratio vs reference]:ratio:' \
                '--pairs=[Interleaved A/B pairs or matrix rounds]:count:' \
                '--warmup=[Warmup pairs or rounds]:count:' \
                '--min-speedup=[Minimum 95% CI lower bound]:ratio:' \
                '--alpha=[Mann-Whitney U alpha threshold]:alpha:' \
                '--pin-core=[Pin runs to Linux CPU core]:core:' \
                '--timeout=[Per-run command timeout in seconds (e.g. 30, 500ms)]:secs:' \
                '--check-output[Fail if stdout SHA-256 differs]' \
                '--heap-track[Capture Linux native peak-live heap diff]' \
                '--fail-on-regression[Exit code 2 if verdict is Slower]' \
                '--format=[Primary output format]:format:(text json md markdown csv sarif junit)' \
                '(-o --out)'{-o,--out}'=[Write primary formatted output to file]:file:_files' \
                '(--markdown --md)'{--markdown,--md}'[Emit GitHub Markdown comparison table]' \
                '--no-footer[Omit attribution footer from Markdown]' \
                '--svg=[Write comparison SVG chart]:file:_files' \
                '--diff-svg=[Write diverging heap diff SVG]:file:_files' \
                '--html=[Write self-contained HTML report]:file:_files' \
                '--theme=[Color theme]:theme:(auto dark light)' \
                '--csv=[Write raw samples as CSV]:file:_files' \
                '--summary-csv=[Write ranked matrix summary as RFC 4180 CSV]:file:_files' \
                '--sarif=[Write SARIF 2.1.0 report]:file:_files' \
                '--junit=[Write JUnit XML report]:file:_files' \
                '--path=[Working directory or git repo path]:directory:_directories' \
                '--json[Emit raw JSON output]' \
                '(-h --help)'{-h,--help}'[Show help]'
            ;;
        snapshot-diff)
            _arguments \
                '--baseline=[Baseline snapshot JSON file]:file:_files' \
                '--candidate=[Candidate snapshot JSON file]:file:_files' \
                '--metric=[Metric to compare]:metric:(wall rss pareto)' \
                '--min-speedup=[Minimum 95% CI lower-bound ratio]:ratio:' \
                '--min-effect-pct=[Minimum effect size in percent]:pct:' \
                '--max-regression-pct=[Max wall regression in percent]:pct:' \
                '--max-wall-regression=[Max wall ratio vs baseline]:ratio:' \
                '--max-rss-pct=[Max peak RSS regression in percent]:pct:' \
                '--max-rss-regression=[Max peak RSS ratio vs baseline]:ratio:' \
                '--alpha=[Mann-Whitney U alpha threshold]:alpha:' \
                '--check-output[Fail if stdout SHA-256 differs]' \
                '--fail-on-regression[Exit code 2 if verdict is Slower]' \
                '--format=[Primary output format]:format:(text json md markdown html junit sarif csv svg)' \
                '--html=[Also write self-contained HTML report]:file:_files' \
                '--junit=[Also write JUnit XML report]:file:_files' \
                '--sarif=[Also write SARIF 2.1.0 report]:file:_files' \
                '--csv=[Also write raw samples as CSV]:file:_files' \
                '--svg=[Also write comparison SVG chart]:file:_files' \
                '--theme=[Color theme]:theme:(auto dark light)' \
                '--no-footer[Omit attribution footer from Markdown]' \
                '(-o --out)'{-o,--out}'=[Write primary formatted output to file]:file:_files' \
                '--json[Emit raw JSON output]' \
                '(-h --help)'{-h,--help}'[Show help]' \
                '1:baseline snapshot:_files' \
                '2:candidate snapshot:_files'
            ;;
        snapshot-info)
            _arguments \
                '--sort-by=[Deterministic snapshot ordering]:sort:(name median rss timestamp none)' \
                '--sort=[Snapshot ordering alias]:sort:(name median rss timestamp none)' \
                '--format=[Output format]:format:(text json md markdown csv)' \
                '--csv=[Also write RFC 4180 CSV summary]:file:_files' \
                '(-o --out)'{-o,--out}'=[Write summary report to file]:file:_files' \
                '--json[Emit raw JSON output]' \
                '(-h --help)'{-h,--help}'[Show help]' \
                '*:snapshot:_files'
            ;;
        suite)
            _arguments \
                '--init[Write a starter oa.toml configuration file]' \
                '--force[Overwrite existing oa.toml when used with --init]' \
                '--list[Validate oa.toml and list configured benchmarks without executing commands]' \
                '--config=[Path to oa.toml suite config]:file:_files' \
                '*--filter=[Filter benchmarks by name or glob]:pattern:' \
                '*--tag=[Filter benchmarks by tag]:tag:' \
                '--dry-run[Validate config and print execution plan]' \
                '--fail-fast[Stop after first failing benchmark]' \
                '--summary[Emit compact summary of counts, geomean speedup, worst regression, and max RSS delta]' \
                '--timeout=[Default per-run command timeout in seconds (e.g. 30, 500ms)]:secs:' \
                '--prepare=[Fallback per-run prepare command]:command:' \
                '--cleanup=[Fallback per-run cleanup command]:command:' \
                '--save-snapshots=[Directory to save candidate snapshots]:directory:_directories' \
                '--format=[Output format]:format:(text json md markdown csv html sarif junit)' \
                '--csv=[Also write RFC 4180 CSV report]:file:_files' \
                '--html=[Also write offline HTML dashboard]:file:_files' \
                '--sarif=[Also write SARIF 2.1.0 report]:file:_files' \
                '--junit=[Also write JUnit XML report]:file:_files' \
                '--theme=[Color theme for HTML output]:theme:(auto dark light)' \
                '(-o --out)'{-o,--out}'=[Write suite report to file]:file:_files' \
                '--json[Emit raw JSON output]' \
                '(-h --help)'{-h,--help}'[Show help]' \
                '1:config:_files'
            ;;
        trend)
            _arguments \
                '--sort=[Snapshot ordering]:sort:(time name none)' \
                '--metric=[Metric tracked for regressions]:metric:(wall rss pareto)' \
                '--threshold=[Regression threshold in percent]:pct:' \
                '--alpha=[Mann-Whitney U alpha threshold]:alpha:' \
                '--fail-on-regression[Exit code 2 if any snapshot regresses]' \
                '--format=[Output format]:format:(text json md markdown csv html sarif junit)' \
                '--csv=[Also write RFC 4180 CSV report]:file:_files' \
                '--html=[Also write offline HTML report]:file:_files' \
                '--sarif=[Also write SARIF 2.1.0 report]:file:_files' \
                '--junit=[Also write JUnit XML report]:file:_files' \
                '--theme=[Color theme for HTML output]:theme:(dark light)' \
                '(-o --out)'{-o,--out}'=[Write trend report to file]:file:_files' \
                '--json[Emit raw JSON output]' \
                '(-h --help)'{-h,--help}'[Show help]' \
                '*:snapshot:_files'
            ;;
        profile-diff)
            _arguments \
                '--top=[Maximum hotspots displayed]:count:' \
                '--min-delta=[Minimum percentage-point delta]:pp:' \
                '--inclusive[Compare inclusive share instead of self share]' \
                '--format=[Output format]:format:(text json md markdown csv html)' \
                '--csv=[Also write RFC 4180 CSV report]:file:_files' \
                '--theme=[Color theme for HTML output]:theme:(auto dark light)' \
                '(-o --out)'{-o,--out}'=[Write diff report to file]:file:_files' \
                '--json[Emit raw JSON output]' \
                '(-h --help)'{-h,--help}'[Show help]' \
                '1:base profile:_files' \
                '2:candidate profile:_files'
            ;;
        bisect)
            _arguments \
                '--good=[Known-good ancestor git revision]:rev:' \
                '--bad=[Known-bad descendant git revision]:rev:' \
                '--bench=[Benchmark command per commit]:command:' \
                '--build=[Optional build command per commit]:command:' \
                '--prepare=[Shell command run before each warmup and timed run]:command:' \
                '--cleanup=[Shell command run after each warmup and timed run]:command:' \
                '--runs=[Interleaved runs per step]:count:' \
                '--warmup=[Warmup pairs per step]:count:' \
                '--threshold=[Wall-time regression threshold in percent]:pct:' \
                '--alpha=[Mann-Whitney U alpha threshold]:alpha:' \
                '--max-rss-regression=[Peak RSS regression threshold in percent]:pct:' \
                '--check-output[Flag stdout SHA-256 divergence as regression]' \
                '--pin-core=[Pin runs to Linux CPU core]:core:' \
                '--timeout=[Per-run command timeout in seconds (e.g. 30, 500ms)]:secs:' \
                '*--copy=[Copy untracked file into detached worktrees]:file:_files' \
                '*--env=[Set environment variable KEY=VAL]:env:' \
                '--format=[Output format]:format:(text json md markdown csv html)' \
                '--markdown=[Write Markdown bisection report]:file:_files' \
                '--csv=[Write RFC 4180 CSV bisection steps]:file:_files' \
                '--html=[Write self-contained HTML bisection report]:file:_files' \
                '--theme=[Color theme]:theme:(auto dark light)' \
                '(-o --out)'{-o,--out}'=[Write report to FILE]:file:_files' \
                '--path=[Git repository directory]:directory:_directories' \
                '--json[Emit raw JSON output]' \
                '(-h --help)'{-h,--help}'[Show help]'
            ;;
        demo)
            _arguments \
                '--json[Emit raw JSON output]' \
                '(-h --help)'{-h,--help}'[Show help]'
            ;;
        doctor)
            _arguments \
                '--format=[Output format]:format:(text json md markdown csv)' \
                '--markdown[Shortcut for --format markdown]' \
                '--md[Shortcut for --format markdown]' \
                '--csv=[Write RFC 4180 CSV check/agent/env rows to file]:file:_files' \
                '(-o --out)'{-o,--out}'=[Write output to file]:file:_files' \
                '--json[Emit raw JSON output]' \
                '(-h --help)'{-h,--help}'[Show help]'
            ;;
        setup)
            _arguments \
                '--agent=[Target coding agent]:agent:(all claude antigravity cursor gemini codex)' \
                '--dry-run[Preview changes without writing files]' \
                '--json[Emit raw JSON output]' \
                '--yes[Accept defaults non-interactively]' \
                '(-h --help)'{-h,--help}'[Show help]'
            ;;
        completions)
            _arguments \
                '1:shell:(bash zsh fish powershell)' \
                '--out=[Write completion script to file]:file:_files' \
                '(-h --help)'{-h,--help}'[Show help]'
            ;;
        man)
            _arguments \
                '(-o --out)'{-o,--out}'=[Write manpage to file]:file:_files' \
                '(-h --help)'{-h,--help}'[Show help]'
            ;;
        mcp)
            _arguments '(-h --help)'{-h,--help}'[Show help]'
            ;;
        help)
            _describe -t commands 'oa command' commands
            ;;
    esac
}

if [ "${funcstack[1]}" = "_oa" ]; then
    _oa "$@"
else
    compdef _oa oa
fi
"#;

const FISH_COMPLETIONS: &str = r#"# Fish completion for oa (Optimize Anything)
# Load with: oa completions fish | source

set -l oa_subcommands init discover benchgen run profile profile-diff evaluate bench checkpoint verify status ledger report diff clean compare snapshot-diff snapshot-info suite trend bisect demo doctor setup completions man mcp help

complete -c oa -f

# Top-level subcommands
complete -c oa -n "__fish_use_subcommand" -a init -d "Initialize an optimization session"
complete -c oa -n "__fish_use_subcommand" -a discover -d "Scan repo for languages, build/test commands, and benchmarks"
complete -c oa -n "__fish_use_subcommand" -a benchgen -d "Synthesize and verify a deterministic benchmark harness"
complete -c oa -n "__fish_use_subcommand" -a run -d "Autonomous profile -> edit -> evaluate -> keep/revert loop"
complete -c oa -n "__fish_use_subcommand" -a profile -d "Profile current code and classify bottleneck"
complete -c oa -n "__fish_use_subcommand" -a profile-diff -d "Compare two profile artifacts side-by-side"
complete -c oa -n "__fish_use_subcommand" -a evaluate -d "Run Cheat Guard, tests, equivalence check, and A/B benchmark"
complete -c oa -n "__fish_use_subcommand" -a bench -d "Alias for evaluate"
complete -c oa -n "__fish_use_subcommand" -a checkpoint -d "Keep verified optimization or revert to best"
complete -c oa -n "__fish_use_subcommand" -a verify -d "Fresh end-to-end verification of HEAD vs baseline"
complete -c oa -n "__fish_use_subcommand" -a status -d "Inspect live session health, locks, and cumulative gain"
complete -c oa -n "__fish_use_subcommand" -a ledger -d "Inspect experiment ledger, Pareto frontier, and dead ends"
complete -c oa -n "__fish_use_subcommand" -a report -d "Generate Markdown, JSON, HTML, CSV, SARIF 2.1.0, or dark/light SVG report"
complete -c oa -n "__fish_use_subcommand" -a diff -d "Export unified patch between baseline and best"
complete -c oa -n "__fish_use_subcommand" -a clean -d "Remove .oa/ shadow worktrees and session state"
complete -c oa -n "__fish_use_subcommand" -a compare -d "Standalone interleaved A/B, snapshot, or matrix comparison"
complete -c oa -n "__fish_use_subcommand" -a snapshot-diff -d "Offline statistical diff of two saved benchmark JSON snapshots"
complete -c oa -n "__fish_use_subcommand" -a snapshot-info -d "Inspect metadata and statistics of 1+ saved benchmark JSON snapshots"
complete -c oa -n "__fish_use_subcommand" -a suite -d "Run a declarative multi-benchmark suite and budgets from oa.toml"
complete -c oa -n "__fish_use_subcommand" -a trend -d "Analyze longitudinal performance and RSS trends across snapshots"
complete -c oa -n "__fish_use_subcommand" -a bisect -d "Statistically bisect a git commit range to find the first regression"
complete -c oa -n "__fish_use_subcommand" -a demo -d "Run a self-contained live demo"
complete -c oa -n "__fish_use_subcommand" -a doctor -d "Inspect local profilers, RSS support, and agent configs"
complete -c oa -n "__fish_use_subcommand" -a setup -d "Register oa MCP server and SKILL.md for coding agents"
complete -c oa -n "__fish_use_subcommand" -a completions -d "Generate bash, zsh, fish, or powershell shell completions"
complete -c oa -n "__fish_use_subcommand" -a man -d "Generate a Unix man(1) roff manual page"
complete -c oa -n "__fish_use_subcommand" -a mcp -d "Run the stdio JSON-RPC 2.0 MCP server"
complete -c oa -n "__fish_use_subcommand" -a help -d "Print top-level or subcommand help"
complete -c oa -n "__fish_use_subcommand" -s h -l help -d "Show help"
complete -c oa -n "__fish_use_subcommand" -s V -l version -d "Show version"

# init
complete -c oa -n "__fish_seen_subcommand_from init" -l bench -r -d "Benchmark command to optimize"
complete -c oa -n "__fish_seen_subcommand_from init" -l test -r -d "Test suite command"
complete -c oa -n "__fish_seen_subcommand_from init" -l build -r -d "Build command"
complete -c oa -n "__fish_seen_subcommand_from init" -l prepare -r -d "Shell command run before each warmup and timed run"
complete -c oa -n "__fish_seen_subcommand_from init" -l cleanup -r -d "Shell command run after each warmup and timed run"
complete -c oa -n "__fish_seen_subcommand_from init" -l profile-cmd -r -d "Profiler command"
complete -c oa -n "__fish_seen_subcommand_from init" -l metric -x -a "wall rss pareto" -d "Primary metric"
complete -c oa -n "__fish_seen_subcommand_from init" -l max-rss-regression -r -d "Max peak RSS ratio vs reference"
complete -c oa -n "__fish_seen_subcommand_from init" -l max-wall-regression -r -d "Max wall ratio vs reference"
complete -c oa -n "__fish_seen_subcommand_from init" -l output-file -r -F -d "Output file for SHA-256 check"
complete -c oa -n "__fish_seen_subcommand_from init" -l lock -r -F -d "Extra file locked by Cheat Guard"
complete -c oa -n "__fish_seen_subcommand_from init" -l no-auto-lock -d "Disable automatic test/bench locking"
complete -c oa -n "__fish_seen_subcommand_from init" -l ignore-line -r -d "Ignore lines containing substring"
complete -c oa -n "__fish_seen_subcommand_from init" -l oracle -r -d "External equivalence oracle command"
complete -c oa -n "__fish_seen_subcommand_from init" -l min-speedup -r -d "Minimum 95% CI lower bound"
complete -c oa -n "__fish_seen_subcommand_from init" -l alpha -r -d "Mann-Whitney U alpha"
complete -c oa -n "__fish_seen_subcommand_from init" -l warmup -r -d "Warmup runs/pairs"
complete -c oa -n "__fish_seen_subcommand_from init" -l pairs -r -d "Interleaved A/B pairs"
complete -c oa -n "__fish_seen_subcommand_from init" -l pin-core -r -d "Pin runs to Linux CPU core"
complete -c oa -n "__fish_seen_subcommand_from init" -l allow-dirty -d "Allow dirty working tree"
complete -c oa -n "__fish_seen_subcommand_from init" -l path -r -a "(__fish_complete_directories)" -d "Target repository directory"
complete -c oa -n "__fish_seen_subcommand_from init" -l json -d "Emit raw JSON output"
complete -c oa -n "__fish_seen_subcommand_from init" -s h -l help -d "Show help"

# profile
complete -c oa -n "__fish_seen_subcommand_from profile" -l cmd -r -d "Standalone command to profile"
complete -c oa -n "__fish_seen_subcommand_from profile" -l mode -x -a "auto python node go perf sample native heaptrack" -d "Profiler backend"
complete -c oa -n "__fish_seen_subcommand_from profile" -l heap-track -d "Attach Linux native LD_PRELOAD heap interposer"
complete -c oa -n "__fish_seen_subcommand_from profile" -l top -r -d "Max hotspots"
complete -c oa -n "__fish_seen_subcommand_from profile" -l diff-from -x -a "baseline best" -d "Compare hotspots against reference"
complete -c oa -n "__fish_seen_subcommand_from profile" -l svg -r -F -d "Write diverging hotspot diff SVG"
complete -c oa -n "__fish_seen_subcommand_from profile" -l theme -x -a "dark light" -d "SVG color theme"
complete -c oa -n "__fish_seen_subcommand_from profile" -l skip-build -d "Skip build_cmd before profiling"
complete -c oa -n "__fish_seen_subcommand_from profile" -l timeout -r -d "Per-run command timeout in seconds"
complete -c oa -n "__fish_seen_subcommand_from profile" -l path -r -a "(__fish_complete_directories)" -d "Target repository directory"
complete -c oa -n "__fish_seen_subcommand_from profile" -l json -d "Emit raw JSON output"
complete -c oa -n "__fish_seen_subcommand_from profile" -s h -l help -d "Show help"

# evaluate / bench
complete -c oa -n "__fish_seen_subcommand_from evaluate bench" -l against -x -a "best baseline" -d "Reference worktree"
complete -c oa -n "__fish_seen_subcommand_from evaluate bench" -l metric -x -a "wall rss pareto" -d "Override metric"
complete -c oa -n "__fish_seen_subcommand_from evaluate bench" -l max-rss-regression -r -d "Max peak RSS ratio vs reference"
complete -c oa -n "__fish_seen_subcommand_from evaluate bench" -l max-wall-regression -r -d "Max wall ratio vs reference"
complete -c oa -n "__fish_seen_subcommand_from evaluate bench" -l pairs -r -d "Interleaved A/B pairs"
complete -c oa -n "__fish_seen_subcommand_from evaluate bench" -l warmup -r -d "Warmup pairs"
complete -c oa -n "__fish_seen_subcommand_from evaluate bench" -l min-speedup -r -d "Minimum 95% CI lower bound"
complete -c oa -n "__fish_seen_subcommand_from evaluate bench" -l alpha -r -d "Mann-Whitney U alpha"
complete -c oa -n "__fish_seen_subcommand_from evaluate bench" -l timeout -r -d "Per-run command timeout in seconds"
complete -c oa -n "__fish_seen_subcommand_from evaluate bench" -l path -r -a "(__fish_complete_directories)" -d "Target repository directory"
complete -c oa -n "__fish_seen_subcommand_from evaluate bench" -l json -d "Emit raw JSON output"
complete -c oa -n "__fish_seen_subcommand_from evaluate bench" -s h -l help -d "Show help"

# checkpoint
complete -c oa -n "__fish_seen_subcommand_from checkpoint" -l keep -d "Keep verified working tree as refs/oa/best"
complete -c oa -n "__fish_seen_subcommand_from checkpoint" -l revert -d "Revert working tree to refs/oa/best"
complete -c oa -n "__fish_seen_subcommand_from checkpoint" -l hypothesis -r -d "Short description of change"
complete -c oa -n "__fish_seen_subcommand_from checkpoint" -l dead-end -r -d "Reason reverted experiment failed"
complete -c oa -n "__fish_seen_subcommand_from checkpoint" -l force -d "Override non-KEEP_RECOMMENDED verdict"
complete -c oa -n "__fish_seen_subcommand_from checkpoint" -l path -r -a "(__fish_complete_directories)" -d "Target repository directory"
complete -c oa -n "__fish_seen_subcommand_from checkpoint" -l json -d "Emit raw JSON output"
complete -c oa -n "__fish_seen_subcommand_from checkpoint" -s h -l help -d "Show help"

# ledger / status / discover
complete -c oa -n "__fish_seen_subcommand_from ledger" -l format -x -a "text json md markdown csv" -d "Output format"
complete -c oa -n "__fish_seen_subcommand_from ledger" -l decision -x -a "all keep revert" -d "Filter by checkpoint action"
complete -c oa -n "__fish_seen_subcommand_from ledger" -l kept -d "Shortcut for --decision keep"
complete -c oa -n "__fish_seen_subcommand_from ledger" -l reverted -d "Shortcut for --decision revert"
complete -c oa -n "__fish_seen_subcommand_from ledger" -l pareto -d "Keep only Pareto-frontier experiments"
complete -c oa -n "__fish_seen_subcommand_from ledger" -l limit -r -d "Maximum entries"
complete -c oa -n "__fish_seen_subcommand_from ledger" -l csv -r -F -d "Write RFC 4180 CSV ledger to file"
complete -c oa -n "__fish_seen_subcommand_from ledger" -s o -l out -r -F -d "Write output to file"
complete -c oa -n "__fish_seen_subcommand_from ledger status" -l path -r -a "(__fish_complete_directories)" -d "Target repository directory"
complete -c oa -n "__fish_seen_subcommand_from ledger status" -l json -d "Emit raw JSON output"
complete -c oa -n "__fish_seen_subcommand_from ledger status" -s h -l help -d "Show help"
complete -c oa -n "__fish_seen_subcommand_from discover" -l path -r -a "(__fish_complete_directories)" -d "Target repository directory"
complete -c oa -n "__fish_seen_subcommand_from discover" -l format -x -a "text json md markdown csv" -d "Output format"
complete -c oa -n "__fish_seen_subcommand_from discover" -l markdown -l md -d "Shortcut for --format markdown"
complete -c oa -n "__fish_seen_subcommand_from discover" -l csv -r -F -d "Write RFC 4180 CSV summary to file"
complete -c oa -n "__fish_seen_subcommand_from discover" -s o -l out -r -F -d "Write output to file"
complete -c oa -n "__fish_seen_subcommand_from discover" -l json -d "Emit raw JSON output"
complete -c oa -n "__fish_seen_subcommand_from discover" -s h -l help -d "Show help"

# report
complete -c oa -n "__fish_seen_subcommand_from report" -l format -x -a "md markdown json svg html csv sarif junit" -d "Output format"
complete -c oa -n "__fish_seen_subcommand_from report" -l theme -x -a "dark light" -d "Color theme"
complete -c oa -n "__fish_seen_subcommand_from report" -l svg -r -F -d "Write SVG report to file"
complete -c oa -n "__fish_seen_subcommand_from report" -l html -r -F -d "Write HTML report to file"
complete -c oa -n "__fish_seen_subcommand_from report" -l csv -r -F -d "Write CSV report to file"
complete -c oa -n "__fish_seen_subcommand_from report" -l sarif -r -F -d "Write SARIF 2.1.0 report to file"
complete -c oa -n "__fish_seen_subcommand_from report" -l junit -r -F -d "Write JUnit XML report to file"
complete -c oa -n "__fish_seen_subcommand_from report" -s o -l out -r -F -d "Write report to file"
complete -c oa -n "__fish_seen_subcommand_from report" -l path -r -a "(__fish_complete_directories)" -d "Target repository directory"
complete -c oa -n "__fish_seen_subcommand_from report" -s h -l help -d "Show help"

# diff
complete -c oa -n "__fish_seen_subcommand_from diff" -l format -x -a "patch json stat" -d "Output format"
complete -c oa -n "__fish_seen_subcommand_from diff" -l out -r -F -d "Write patch to file"
complete -c oa -n "__fish_seen_subcommand_from diff" -l patch -r -F -d "Write patch to file"
complete -c oa -n "__fish_seen_subcommand_from diff" -l stat -d "Emit diffstat only"
complete -c oa -n "__fish_seen_subcommand_from diff" -l path -r -a "(__fish_complete_directories)" -d "Target repository directory"
complete -c oa -n "__fish_seen_subcommand_from diff" -l json -d "Emit raw JSON output"
complete -c oa -n "__fish_seen_subcommand_from diff" -s h -l help -d "Show help"

# clean
complete -c oa -n "__fish_seen_subcommand_from clean" -l refs -d "Also delete refs/oa/* git references"
complete -c oa -n "__fish_seen_subcommand_from clean" -l path -r -a "(__fish_complete_directories)" -d "Target repository directory"
complete -c oa -n "__fish_seen_subcommand_from clean" -l json -d "Emit raw JSON output"
complete -c oa -n "__fish_seen_subcommand_from clean" -s h -l help -d "Show help"

# benchgen
complete -c oa -n "__fish_seen_subcommand_from benchgen" -l target-ms -r -d "Target workload duration in ms"
complete -c oa -n "__fish_seen_subcommand_from benchgen" -l out -r -F -d "Output path for generated harness"
complete -c oa -n "__fish_seen_subcommand_from benchgen" -l force -d "Generate even if benchmark exists"
complete -c oa -n "__fish_seen_subcommand_from benchgen" -l skip-verify -d "Skip 3-run determinism verification"
complete -c oa -n "__fish_seen_subcommand_from benchgen" -l path -r -a "(__fish_complete_directories)" -d "Target repository directory"
complete -c oa -n "__fish_seen_subcommand_from benchgen" -l json -d "Emit raw JSON output"
complete -c oa -n "__fish_seen_subcommand_from benchgen" -s h -l help -d "Show help"

# run
complete -c oa -n "__fish_seen_subcommand_from run" -l agent -x -a "claude codex gemini opencode cmd" -d "Agent CLI adapter"
complete -c oa -n "__fish_seen_subcommand_from run" -l agent-cmd -r -d "Custom agent command"
complete -c oa -n "__fish_seen_subcommand_from run" -l bench -r -d "Benchmark command"
complete -c oa -n "__fish_seen_subcommand_from run" -l test -r -d "Test suite command"
complete -c oa -n "__fish_seen_subcommand_from run" -l build -r -d "Build command"
complete -c oa -n "__fish_seen_subcommand_from run" -l prepare -r -d "Shell command run before each warmup and timed run"
complete -c oa -n "__fish_seen_subcommand_from run" -l cleanup -r -d "Shell command run after each warmup and timed run"
complete -c oa -n "__fish_seen_subcommand_from run" -l profile-cmd -r -d "Profiler command"
complete -c oa -n "__fish_seen_subcommand_from run" -l heap-track -d "Attach Linux native LD_PRELOAD heap tracker"
complete -c oa -n "__fish_seen_subcommand_from run" -l metric -x -a "wall rss pareto" -d "Objective metric"
complete -c oa -n "__fish_seen_subcommand_from run" -l max-rss-regression -r -d "Max peak RSS ratio vs reference"
complete -c oa -n "__fish_seen_subcommand_from run" -l max-wall-regression -r -d "Max wall ratio vs reference"
complete -c oa -n "__fish_seen_subcommand_from run" -l max-iters -r -d "Maximum iterations"
complete -c oa -n "__fish_seen_subcommand_from run" -l max-stale -r -d "Stop after N consecutive non-kept iterations"
complete -c oa -n "__fish_seen_subcommand_from run" -l pairs -r -d "Interleaved A/B pairs"
complete -c oa -n "__fish_seen_subcommand_from run" -l warmup -r -d "Warmup pairs"
complete -c oa -n "__fish_seen_subcommand_from run" -l min-speedup -r -d "Minimum 95% CI lower bound"
complete -c oa -n "__fish_seen_subcommand_from run" -l alpha -r -d "Mann-Whitney U alpha"
complete -c oa -n "__fish_seen_subcommand_from run" -l pin-core -r -d "Pin runs to Linux CPU core"
complete -c oa -n "__fish_seen_subcommand_from run" -l timeout -r -d "Per-run command timeout in seconds"
complete -c oa -n "__fish_seen_subcommand_from run" -l allow-dirty -d "Allow dirty working tree"
complete -c oa -n "__fish_seen_subcommand_from run" -l dry-run -d "Write prompt without invoking agent"
complete -c oa -n "__fish_seen_subcommand_from run" -l path -r -a "(__fish_complete_directories)" -d "Target repository directory"
complete -c oa -n "__fish_seen_subcommand_from run" -l json -d "Emit raw JSON output"
complete -c oa -n "__fish_seen_subcommand_from run" -s h -l help -d "Show help"

# verify
complete -c oa -n "__fish_seen_subcommand_from verify" -l metric -x -a "wall rss pareto" -d "Override metric"
complete -c oa -n "__fish_seen_subcommand_from verify" -l max-rss-regression -r -d "Max peak RSS ratio vs reference"
complete -c oa -n "__fish_seen_subcommand_from verify" -l max-wall-regression -r -d "Max wall ratio vs reference"
complete -c oa -n "__fish_seen_subcommand_from verify" -l pairs -r -d "Interleaved A/B pairs"
complete -c oa -n "__fish_seen_subcommand_from verify" -l warmup -r -d "Warmup pairs"
complete -c oa -n "__fish_seen_subcommand_from verify" -l min-speedup -r -d "Minimum 95% CI lower bound"
complete -c oa -n "__fish_seen_subcommand_from verify" -l alpha -r -d "Mann-Whitney U alpha"
complete -c oa -n "__fish_seen_subcommand_from verify" -l timeout -r -d "Per-run command timeout in seconds"
complete -c oa -n "__fish_seen_subcommand_from verify" -l format -x -a "text json md markdown csv sarif junit" -d "Output format"
complete -c oa -n "__fish_seen_subcommand_from verify" -l markdown -d "Shorthand for --format md"
complete -c oa -n "__fish_seen_subcommand_from verify" -l md -d "Shorthand for --format md"
complete -c oa -n "__fish_seen_subcommand_from verify" -l no-footer -d "Omit Markdown attribution footer"
complete -c oa -n "__fish_seen_subcommand_from verify" -l csv -r -F -d "Write RFC 4180 CSV summary to file"
complete -c oa -n "__fish_seen_subcommand_from verify" -l sarif -r -F -d "Write SARIF 2.1.0 report to file"
complete -c oa -n "__fish_seen_subcommand_from verify" -l junit -r -F -d "Write JUnit XML report to file"
complete -c oa -n "__fish_seen_subcommand_from verify" -s o -l out -r -F -d "Write formatted output to file"
complete -c oa -n "__fish_seen_subcommand_from verify" -l path -r -a "(__fish_complete_directories)" -d "Target repository directory"
complete -c oa -n "__fish_seen_subcommand_from verify" -l json -d "Shorthand for --format json"
complete -c oa -n "__fish_seen_subcommand_from verify" -s h -l help -d "Show help"

# compare
complete -c oa -n "__fish_seen_subcommand_from compare" -s a -l a -l cmd-a -r -d "Command A"
complete -c oa -n "__fish_seen_subcommand_from compare" -s b -l b -l cmd-b -r -d "Command B"
complete -c oa -n "__fish_seen_subcommand_from compare" -l matrix -d "Force balanced multi-candidate matrix mode"
complete -c oa -n "__fish_seen_subcommand_from compare" -l git -r -d "Compare git revision or range"
complete -c oa -n "__fish_seen_subcommand_from compare" -l git-refs -r -d "Compare 2+ comma-separated git revisions"
complete -c oa -n "__fish_seen_subcommand_from compare" -l save-snapshot -r -F -d "Save baseline or single-command distribution snapshot"
complete -c oa -n "__fish_seen_subcommand_from compare" -l baseline-snapshot -r -F -d "Compare candidate against saved baseline snapshot"
complete -c oa -n "__fish_seen_subcommand_from compare" -l label -r -d "Label for saved snapshot or candidate"
complete -c oa -n "__fish_seen_subcommand_from compare" -l bench -r -d "Benchmark command for --git / --git-refs / snapshot"
complete -c oa -n "__fish_seen_subcommand_from compare" -l build -r -d "Build command per worktree"
complete -c oa -n "__fish_seen_subcommand_from compare" -l prepare -r -d "Shell command run before each warmup and timed run"
complete -c oa -n "__fish_seen_subcommand_from compare" -l cleanup -r -d "Shell command run after each warmup and timed run"
complete -c oa -n "__fish_seen_subcommand_from compare" -l copy -r -F -d "Copy untracked file into detached worktrees"
complete -c oa -n "__fish_seen_subcommand_from compare" -l env -r -d "Set environment variable KEY=VAL"
complete -c oa -n "__fish_seen_subcommand_from compare" -l metric -x -a "wall rss pareto" -d "Metric to compare"
complete -c oa -n "__fish_seen_subcommand_from compare" -l max-rss-regression -r -d "Max peak RSS ratio vs reference"
complete -c oa -n "__fish_seen_subcommand_from compare" -l max-wall-regression -r -d "Max wall ratio vs reference"
complete -c oa -n "__fish_seen_subcommand_from compare" -l pairs -r -d "Interleaved A/B pairs or matrix rounds"
complete -c oa -n "__fish_seen_subcommand_from compare" -l warmup -r -d "Warmup pairs or rounds"
complete -c oa -n "__fish_seen_subcommand_from compare" -l min-speedup -r -d "Minimum 95% CI lower bound"
complete -c oa -n "__fish_seen_subcommand_from compare" -l alpha -r -d "Mann-Whitney U alpha"
complete -c oa -n "__fish_seen_subcommand_from compare" -l pin-core -r -d "Pin runs to Linux CPU core"
complete -c oa -n "__fish_seen_subcommand_from compare" -l timeout -r -d "Per-run command timeout in seconds"
complete -c oa -n "__fish_seen_subcommand_from compare" -l check-output -d "Fail if stdout SHA-256 differs"
complete -c oa -n "__fish_seen_subcommand_from compare" -l heap-track -d "Capture Linux native peak-live heap diff"
complete -c oa -n "__fish_seen_subcommand_from compare" -l fail-on-regression -d "Exit code 2 if verdict is Slower"
complete -c oa -n "__fish_seen_subcommand_from compare" -l format -x -a "text json md markdown csv sarif junit" -d "Primary output format"
complete -c oa -n "__fish_seen_subcommand_from compare" -s o -l out -r -F -d "Write primary formatted output to file"
complete -c oa -n "__fish_seen_subcommand_from compare" -l markdown -l md -d "Emit GitHub Markdown comparison table"
complete -c oa -n "__fish_seen_subcommand_from compare" -l no-footer -d "Omit attribution footer from Markdown"
complete -c oa -n "__fish_seen_subcommand_from compare" -l svg -r -F -d "Write comparison SVG chart"
complete -c oa -n "__fish_seen_subcommand_from compare" -l diff-svg -r -F -d "Write diverging heap diff SVG"
complete -c oa -n "__fish_seen_subcommand_from compare" -l html -r -F -d "Write self-contained HTML report"
complete -c oa -n "__fish_seen_subcommand_from compare" -l theme -x -a "auto dark light" -d "Color theme"
complete -c oa -n "__fish_seen_subcommand_from compare" -l csv -r -F -d "Write raw samples as CSV"
complete -c oa -n "__fish_seen_subcommand_from compare" -l summary-csv -r -F -d "Write ranked matrix summary as RFC 4180 CSV"
complete -c oa -n "__fish_seen_subcommand_from compare" -l sarif -r -F -d "Write SARIF 2.1.0 report"
complete -c oa -n "__fish_seen_subcommand_from compare" -l junit -r -F -d "Write JUnit XML report"
complete -c oa -n "__fish_seen_subcommand_from compare" -l path -r -a "(__fish_complete_directories)" -d "Working directory or git repo path"
complete -c oa -n "__fish_seen_subcommand_from compare" -l json -d "Emit raw JSON output"
complete -c oa -n "__fish_seen_subcommand_from compare" -s h -l help -d "Show help"

# snapshot-diff
complete -c oa -n "__fish_seen_subcommand_from snapshot-diff" -F
complete -c oa -n "__fish_seen_subcommand_from snapshot-diff" -l baseline -r -F -d "Baseline snapshot JSON file"
complete -c oa -n "__fish_seen_subcommand_from snapshot-diff" -l candidate -r -F -d "Candidate snapshot JSON file"
complete -c oa -n "__fish_seen_subcommand_from snapshot-diff" -l metric -x -a "wall rss pareto" -d "Metric to compare"
complete -c oa -n "__fish_seen_subcommand_from snapshot-diff" -l min-speedup -r -d "Minimum 95% CI lower-bound ratio"
complete -c oa -n "__fish_seen_subcommand_from snapshot-diff" -l min-effect-pct -r -d "Minimum effect size in percent"
complete -c oa -n "__fish_seen_subcommand_from snapshot-diff" -l max-regression-pct -r -d "Max wall regression in percent"
complete -c oa -n "__fish_seen_subcommand_from snapshot-diff" -l max-wall-regression -r -d "Max wall ratio vs baseline"
complete -c oa -n "__fish_seen_subcommand_from snapshot-diff" -l max-rss-pct -r -d "Max peak RSS regression in percent"
complete -c oa -n "__fish_seen_subcommand_from snapshot-diff" -l max-rss-regression -r -d "Max peak RSS ratio vs baseline"
complete -c oa -n "__fish_seen_subcommand_from snapshot-diff" -l alpha -r -d "Mann-Whitney U alpha"
complete -c oa -n "__fish_seen_subcommand_from snapshot-diff" -l check-output -d "Fail if stdout SHA-256 differs"
complete -c oa -n "__fish_seen_subcommand_from snapshot-diff" -l fail-on-regression -d "Exit code 2 if verdict is Slower"
complete -c oa -n "__fish_seen_subcommand_from snapshot-diff" -l format -x -a "text json md markdown html junit sarif csv svg" -d "Primary output format"
complete -c oa -n "__fish_seen_subcommand_from snapshot-diff" -l html -r -F -d "Also write offline HTML report"
complete -c oa -n "__fish_seen_subcommand_from snapshot-diff" -l junit -r -F -d "Also write JUnit XML report"
complete -c oa -n "__fish_seen_subcommand_from snapshot-diff" -l sarif -r -F -d "Also write SARIF 2.1.0 report"
complete -c oa -n "__fish_seen_subcommand_from snapshot-diff" -l csv -r -F -d "Also write raw samples as CSV"
complete -c oa -n "__fish_seen_subcommand_from snapshot-diff" -l svg -r -F -d "Also write comparison SVG chart"
complete -c oa -n "__fish_seen_subcommand_from snapshot-diff" -l theme -x -a "auto dark light" -d "Color theme"
complete -c oa -n "__fish_seen_subcommand_from snapshot-diff" -l no-footer -d "Omit attribution footer from Markdown"
complete -c oa -n "__fish_seen_subcommand_from snapshot-diff" -s o -l out -r -F -d "Write report to file"
complete -c oa -n "__fish_seen_subcommand_from snapshot-diff" -l json -d "Emit raw JSON output"
complete -c oa -n "__fish_seen_subcommand_from snapshot-diff" -s h -l help -d "Show help"

# snapshot-info
complete -c oa -n "__fish_seen_subcommand_from snapshot-info" -F
complete -c oa -n "__fish_seen_subcommand_from snapshot-info" -l sort-by -x -a "name median rss timestamp none" -d "Deterministic snapshot ordering"
complete -c oa -n "__fish_seen_subcommand_from snapshot-info" -l sort -x -a "name median rss timestamp none" -d "Snapshot ordering alias"
complete -c oa -n "__fish_seen_subcommand_from snapshot-info" -l format -x -a "text json md markdown csv" -d "Output format"
complete -c oa -n "__fish_seen_subcommand_from snapshot-info" -l csv -r -F -d "Also write RFC 4180 CSV summary"
complete -c oa -n "__fish_seen_subcommand_from snapshot-info" -s o -l out -r -F -d "Write summary report to file"
complete -c oa -n "__fish_seen_subcommand_from snapshot-info" -l json -d "Emit raw JSON output"
complete -c oa -n "__fish_seen_subcommand_from snapshot-info" -s h -l help -d "Show help"

# suite
complete -c oa -n "__fish_seen_subcommand_from suite" -F
complete -c oa -n "__fish_seen_subcommand_from suite" -l init -d "Write a starter oa.toml configuration file"
complete -c oa -n "__fish_seen_subcommand_from suite" -l force -d "Overwrite existing oa.toml when used with --init"
complete -c oa -n "__fish_seen_subcommand_from suite" -l list -d "Validate oa.toml and list configured benchmarks without running"
complete -c oa -n "__fish_seen_subcommand_from suite" -l config -r -F -d "Path to oa.toml config"
complete -c oa -n "__fish_seen_subcommand_from suite" -l filter -r -d "Filter benchmarks by name or glob"
complete -c oa -n "__fish_seen_subcommand_from suite" -l tag -r -d "Filter benchmarks by tag"
complete -c oa -n "__fish_seen_subcommand_from suite" -l dry-run -d "Validate oa.toml and print execution plan"
complete -c oa -n "__fish_seen_subcommand_from suite" -l fail-fast -d "Stop after first failing benchmark"
complete -c oa -n "__fish_seen_subcommand_from suite" -l summary -d "Emit compact suite summary"
complete -c oa -n "__fish_seen_subcommand_from suite" -l timeout -r -d "Default per-run command timeout in seconds"
complete -c oa -n "__fish_seen_subcommand_from suite" -l prepare -r -d "Fallback per-run prepare command"
complete -c oa -n "__fish_seen_subcommand_from suite" -l cleanup -r -d "Fallback per-run cleanup command"
complete -c oa -n "__fish_seen_subcommand_from suite" -l save-snapshots -r -d "Directory to save candidate snapshots"
complete -c oa -n "__fish_seen_subcommand_from suite" -l format -x -a "text json md markdown csv html sarif junit" -d "Output format"
complete -c oa -n "__fish_seen_subcommand_from suite" -l csv -r -F -d "Also write RFC 4180 CSV report"
complete -c oa -n "__fish_seen_subcommand_from suite" -l html -r -F -d "Also write offline HTML dashboard"
complete -c oa -n "__fish_seen_subcommand_from suite" -l sarif -r -F -d "Also write SARIF 2.1.0 report"
complete -c oa -n "__fish_seen_subcommand_from suite" -l junit -r -F -d "Also write JUnit XML report"
complete -c oa -n "__fish_seen_subcommand_from suite" -l theme -x -a "auto dark light" -d "Color theme for HTML output"
complete -c oa -n "__fish_seen_subcommand_from suite" -s o -l out -r -F -d "Write suite report to file"
complete -c oa -n "__fish_seen_subcommand_from suite" -l json -d "Emit raw JSON output"
complete -c oa -n "__fish_seen_subcommand_from suite" -s h -l help -d "Show help"

# trend
complete -c oa -n "__fish_seen_subcommand_from trend" -F
complete -c oa -n "__fish_seen_subcommand_from trend" -l sort -x -a "time name none" -d "Snapshot ordering"
complete -c oa -n "__fish_seen_subcommand_from trend" -l metric -x -a "wall rss pareto" -d "Metric tracked for regressions"
complete -c oa -n "__fish_seen_subcommand_from trend" -l threshold -r -d "Regression threshold in percent"
complete -c oa -n "__fish_seen_subcommand_from trend" -l alpha -r -d "Mann-Whitney U alpha"
complete -c oa -n "__fish_seen_subcommand_from trend" -l fail-on-regression -d "Exit code 2 if any snapshot regresses"
complete -c oa -n "__fish_seen_subcommand_from trend" -l format -x -a "text json md markdown csv html sarif junit" -d "Output format"
complete -c oa -n "__fish_seen_subcommand_from trend" -l csv -r -F -d "Also write RFC 4180 CSV report"
complete -c oa -n "__fish_seen_subcommand_from trend" -l html -r -F -d "Also write offline HTML report"
complete -c oa -n "__fish_seen_subcommand_from trend" -l sarif -r -F -d "Also write SARIF 2.1.0 report"
complete -c oa -n "__fish_seen_subcommand_from trend" -l junit -r -F -d "Also write JUnit XML report"
complete -c oa -n "__fish_seen_subcommand_from trend" -l theme -x -a "dark light" -d "Color theme for HTML output"
complete -c oa -n "__fish_seen_subcommand_from trend" -s o -l out -r -F -d "Write trend report to file"
complete -c oa -n "__fish_seen_subcommand_from trend" -l json -d "Emit raw JSON output"
complete -c oa -n "__fish_seen_subcommand_from trend" -s h -l help -d "Show help"

# profile-diff
complete -c oa -n "__fish_seen_subcommand_from profile-diff" -F
complete -c oa -n "__fish_seen_subcommand_from profile-diff" -l top -r -d "Maximum hotspots displayed"
complete -c oa -n "__fish_seen_subcommand_from profile-diff" -l min-delta -r -d "Minimum percentage-point delta"
complete -c oa -n "__fish_seen_subcommand_from profile-diff" -l inclusive -d "Compare inclusive share instead of self share"
complete -c oa -n "__fish_seen_subcommand_from profile-diff" -l format -x -a "text json md markdown csv html" -d "Output format"
complete -c oa -n "__fish_seen_subcommand_from profile-diff" -l csv -r -F -d "Also write RFC 4180 CSV report"
complete -c oa -n "__fish_seen_subcommand_from profile-diff" -l theme -x -a "auto dark light" -d "Color theme for HTML output"
complete -c oa -n "__fish_seen_subcommand_from profile-diff" -s o -l out -r -F -d "Write diff report to file"
complete -c oa -n "__fish_seen_subcommand_from profile-diff" -l json -d "Emit raw JSON output"
complete -c oa -n "__fish_seen_subcommand_from profile-diff" -s h -l help -d "Show help"

# bisect
complete -c oa -n "__fish_seen_subcommand_from bisect" -l good -r -d "Known-good ancestor git revision"
complete -c oa -n "__fish_seen_subcommand_from bisect" -l bad -r -d "Known-bad descendant git revision"
complete -c oa -n "__fish_seen_subcommand_from bisect" -l bench -r -d "Benchmark command per commit"
complete -c oa -n "__fish_seen_subcommand_from bisect" -l build -r -d "Optional build command per commit"
complete -c oa -n "__fish_seen_subcommand_from bisect" -l prepare -r -d "Shell command run before each warmup and timed run"
complete -c oa -n "__fish_seen_subcommand_from bisect" -l cleanup -r -d "Shell command run after each warmup and timed run"
complete -c oa -n "__fish_seen_subcommand_from bisect" -l runs -r -d "Interleaved runs per step"
complete -c oa -n "__fish_seen_subcommand_from bisect" -l warmup -r -d "Warmup pairs per step"
complete -c oa -n "__fish_seen_subcommand_from bisect" -l threshold -r -d "Wall-time regression threshold in percent"
complete -c oa -n "__fish_seen_subcommand_from bisect" -l alpha -r -d "Mann-Whitney U alpha"
complete -c oa -n "__fish_seen_subcommand_from bisect" -l max-rss-regression -r -d "Peak RSS regression threshold in percent"
complete -c oa -n "__fish_seen_subcommand_from bisect" -l check-output -d "Flag stdout SHA-256 divergence as regression"
complete -c oa -n "__fish_seen_subcommand_from bisect" -l pin-core -r -d "Pin runs to Linux CPU core"
complete -c oa -n "__fish_seen_subcommand_from bisect" -l timeout -r -d "Per-run command timeout in seconds"
complete -c oa -n "__fish_seen_subcommand_from bisect" -l copy -r -F -d "Copy untracked file into detached worktrees"
complete -c oa -n "__fish_seen_subcommand_from bisect" -l env -r -d "Set environment variable KEY=VAL"
complete -c oa -n "__fish_seen_subcommand_from bisect" -l format -x -a "text json md markdown csv html" -d "Output format"
complete -c oa -n "__fish_seen_subcommand_from bisect" -l markdown -r -F -d "Write Markdown bisection report"
complete -c oa -n "__fish_seen_subcommand_from bisect" -l csv -r -F -d "Write RFC 4180 CSV bisection steps"
complete -c oa -n "__fish_seen_subcommand_from bisect" -l html -r -F -d "Write self-contained HTML bisection report"
complete -c oa -n "__fish_seen_subcommand_from bisect" -l theme -x -a "auto dark light" -d "Color theme"
complete -c oa -n "__fish_seen_subcommand_from bisect" -s o -l out -r -F -d "Write report to file"
complete -c oa -n "__fish_seen_subcommand_from bisect" -l path -r -a "(__fish_complete_directories)" -d "Git repository directory"
complete -c oa -n "__fish_seen_subcommand_from bisect" -l json -d "Emit raw JSON output"
complete -c oa -n "__fish_seen_subcommand_from bisect" -s h -l help -d "Show help"

# demo / doctor
complete -c oa -n "__fish_seen_subcommand_from demo" -l json -d "Emit raw JSON output"
complete -c oa -n "__fish_seen_subcommand_from demo" -s h -l help -d "Show help"
complete -c oa -n "__fish_seen_subcommand_from doctor" -l format -x -a "text json md markdown csv" -d "Output format"
complete -c oa -n "__fish_seen_subcommand_from doctor" -l markdown -l md -d "Shortcut for --format markdown"
complete -c oa -n "__fish_seen_subcommand_from doctor" -l csv -r -F -d "Write RFC 4180 CSV rows to file"
complete -c oa -n "__fish_seen_subcommand_from doctor" -s o -l out -r -F -d "Write output to file"
complete -c oa -n "__fish_seen_subcommand_from doctor" -l json -d "Emit raw JSON output"
complete -c oa -n "__fish_seen_subcommand_from doctor" -s h -l help -d "Show help"

# setup
complete -c oa -n "__fish_seen_subcommand_from setup" -l agent -x -a "all claude antigravity cursor gemini codex" -d "Target coding agent"
complete -c oa -n "__fish_seen_subcommand_from setup" -l dry-run -d "Preview changes without writing files"
complete -c oa -n "__fish_seen_subcommand_from setup" -l json -d "Emit raw JSON output"
complete -c oa -n "__fish_seen_subcommand_from setup" -l yes -d "Accept defaults non-interactively"
complete -c oa -n "__fish_seen_subcommand_from setup" -s h -l help -d "Show help"

# completions
complete -c oa -n "__fish_seen_subcommand_from completions" -a "bash zsh fish powershell" -d "Target shell"
complete -c oa -n "__fish_seen_subcommand_from completions" -l out -r -F -d "Write completion script to file"
complete -c oa -n "__fish_seen_subcommand_from completions" -s h -l help -d "Show help"

# man
complete -c oa -n "__fish_seen_subcommand_from man" -s o -l out -r -F -d "Write manpage to file"
complete -c oa -n "__fish_seen_subcommand_from man" -s h -l help -d "Show help"

# mcp
complete -c oa -n "__fish_seen_subcommand_from mcp" -s h -l help -d "Show help"

# help
complete -c oa -n "__fish_seen_subcommand_from help" -a "$oa_subcommands" -d "Subcommand"
"#;

const POWERSHELL_COMPLETIONS: &str = r#"# PowerShell completion for oa (Optimize Anything)
# Load with: oa completions powershell | Out-String | Invoke-Expression

Register-ArgumentCompleter -Native -CommandName oa -ScriptBlock {
    param($wordToComplete, $commandAst, $cursorPosition)

    $subcommands = @(
        @{ Name = 'init'; Desc = 'Initialize an optimization session' }
        @{ Name = 'discover'; Desc = 'Scan repo for languages, build/test commands, and benchmarks' }
        @{ Name = 'benchgen'; Desc = 'Synthesize and verify a deterministic benchmark harness' }
        @{ Name = 'run'; Desc = 'Autonomous profile -> edit -> evaluate -> keep/revert loop' }
        @{ Name = 'profile'; Desc = 'Profile current code and classify bottleneck' }
        @{ Name = 'profile-diff'; Desc = 'Compare two profile artifacts side-by-side' }
        @{ Name = 'evaluate'; Desc = 'Run Cheat Guard, tests, equivalence check, and A/B benchmark' }
        @{ Name = 'bench'; Desc = 'Alias for evaluate' }
        @{ Name = 'checkpoint'; Desc = 'Keep verified optimization or revert to best' }
        @{ Name = 'verify'; Desc = 'Fresh end-to-end verification of HEAD vs baseline' }
        @{ Name = 'status'; Desc = 'Inspect live session health, locks, and cumulative gain' }
        @{ Name = 'ledger'; Desc = 'Inspect experiment ledger, Pareto frontier, and dead ends' }
        @{ Name = 'report'; Desc = 'Generate Markdown, JSON, HTML, CSV, SARIF 2.1.0, or SVG report' }
        @{ Name = 'diff'; Desc = 'Export unified patch between baseline and best' }
        @{ Name = 'clean'; Desc = 'Remove .oa/ shadow worktrees and session state' }
        @{ Name = 'compare'; Desc = 'Standalone interleaved A/B, snapshot, or matrix comparison' }
        @{ Name = 'snapshot-diff'; Desc = 'Offline statistical diff of two saved benchmark JSON snapshots' }
        @{ Name = 'snapshot-info'; Desc = 'Inspect metadata and statistics of 1+ saved benchmark JSON snapshots' }
        @{ Name = 'suite'; Desc = 'Run a declarative multi-benchmark suite and budgets from oa.toml' }
        @{ Name = 'trend'; Desc = 'Analyze longitudinal performance and RSS trends across snapshots' }
        @{ Name = 'bisect'; Desc = 'Statistically bisect a git commit range to find the first regression' }
        @{ Name = 'demo'; Desc = 'Run a self-contained live demo' }
        @{ Name = 'doctor'; Desc = 'Inspect local profilers, RSS support, stability audit, and agents' }
        @{ Name = 'setup'; Desc = 'Register oa MCP server and SKILL.md for coding agents' }
        @{ Name = 'completions'; Desc = 'Generate bash, zsh, fish, or powershell shell completions' }
        @{ Name = 'man'; Desc = 'Generate a Unix man(1) roff manual page' }
        @{ Name = 'mcp'; Desc = 'Run the stdio JSON-RPC 2.0 MCP server' }
        @{ Name = 'help'; Desc = 'Print top-level or subcommand help' }
    )

    $subcommandFlags = @{
        'init'         = @('--bench', '--test', '--build', '--prepare', '--cleanup', '--profile-cmd', '--metric', '--max-rss-regression', '--max-wall-regression', '--output-file', '--lock', '--no-auto-lock', '--ignore-line', '--oracle', '--min-speedup', '--alpha', '--warmup', '--pairs', '--pin-core', '--allow-dirty', '--path', '--json', '--help')
        'discover'     = @('--path', '--format', '--markdown', '--md', '--csv', '-o', '--out', '--json', '--help')
        'benchgen'     = @('--target-ms', '--out', '--force', '--skip-verify', '--path', '--json', '--help')
        'run'          = @('--agent', '--agent-cmd', '--bench', '--test', '--build', '--prepare', '--cleanup', '--profile-cmd', '--heap-track', '--metric', '--max-rss-regression', '--max-wall-regression', '--max-iters', '--max-stale', '--pairs', '--warmup', '--min-speedup', '--alpha', '--pin-core', '--timeout', '--allow-dirty', '--dry-run', '--path', '--json', '--help')
        'profile'      = @('--cmd', '--mode', '--heap-track', '--top', '--diff-from', '--svg', '--theme', '--skip-build', '--timeout', '--path', '--json', '--help')
        'profile-diff' = @('--top', '--min-delta', '--inclusive', '--format', '--csv', '--theme', '-o', '--out', '--json', '--help')
        'evaluate'     = @('--against', '--metric', '--max-rss-regression', '--max-wall-regression', '--pairs', '--warmup', '--min-speedup', '--alpha', '--timeout', '--path', '--json', '--help')
        'bench'        = @('--against', '--metric', '--max-rss-regression', '--max-wall-regression', '--pairs', '--warmup', '--min-speedup', '--alpha', '--timeout', '--path', '--json', '--help')
        'checkpoint'   = @('--keep', '--revert', '--hypothesis', '--dead-end', '--force', '--path', '--json', '--help')
        'verify'       = @('--metric', '--max-rss-regression', '--max-wall-regression', '--pairs', '--warmup', '--min-speedup', '--alpha', '--timeout', '--format', '--markdown', '--md', '--no-footer', '--csv', '--sarif', '--junit', '-o', '--out', '--path', '--json', '--help')
        'status'       = @('--path', '--json', '--help')
        'ledger'       = @('--format', '--decision', '--kept', '--reverted', '--pareto', '--limit', '--csv', '-o', '--out', '--path', '--json', '--help')
        'report'       = @('--format', '--theme', '--svg', '--html', '--csv', '--sarif', '--junit', '-o', '--out', '--path', '--help')
        'diff'         = @('--format', '--out', '--patch', '--stat', '--path', '--json', '--help')
        'clean'        = @('--refs', '--path', '--json', '--help')
        'compare'       = @('-a', '--a', '--cmd-a', '-b', '--b', '--cmd-b', '--matrix', '--git', '--git-refs', '--save-snapshot', '--baseline-snapshot', '--label', '--bench', '--build', '--prepare', '--cleanup', '--copy', '--env', '--metric', '--max-rss-regression', '--max-wall-regression', '--pairs', '--warmup', '--min-speedup', '--alpha', '--pin-core', '--timeout', '--check-output', '--heap-track', '--fail-on-regression', '--format', '-o', '--out', '--markdown', '--md', '--no-footer', '--svg', '--diff-svg', '--html', '--theme', '--csv', '--summary-csv', '--sarif', '--junit', '--path', '--json', '--help')
        'snapshot-diff' = @('--baseline', '--candidate', '--metric', '--min-speedup', '--min-effect-pct', '--max-regression-pct', '--max-wall-regression', '--max-rss-pct', '--max-rss-regression', '--alpha', '--check-output', '--fail-on-regression', '--format', '--html', '--junit', '--sarif', '--csv', '--svg', '--theme', '--no-footer', '-o', '--out', '--json', '--help')
        'snapshot-info' = @('--sort-by', '--sort', '--format', '--csv', '-o', '--out', '--json', '--help')
        'suite'         = @('--init', '--force', '--list', '--config', '--filter', '--tag', '--dry-run', '--fail-fast', '--summary', '--timeout', '--prepare', '--cleanup', '--save-snapshots', '--format', '--csv', '--html', '--sarif', '--junit', '--theme', '-o', '--out', '--json', '--help')
        'trend'        = @('--sort', '--metric', '--threshold', '--alpha', '--fail-on-regression', '--format', '--csv', '--html', '--sarif', '--junit', '--theme', '-o', '--out', '--json', '--help')
        'bisect'       = @('--good', '--bad', '--bench', '--build', '--prepare', '--cleanup', '--runs', '--warmup', '--threshold', '--alpha', '--max-rss-regression', '--check-output', '--pin-core', '--timeout', '--copy', '--env', '--format', '--markdown', '--csv', '--html', '--theme', '-o', '--out', '--path', '--json', '--help')
        'demo'         = @('--json', '--help')
        'doctor'       = @('--format', '--markdown', '--md', '--csv', '-o', '--out', '--json', '--help')
        'setup'        = @('--agent', '--dry-run', '--json', '--yes', '--help')
        'completions'  = @('bash', 'zsh', 'fish', 'powershell', '--out', '--help')
        'man'          = @('-o', '--out', '--help')
        'mcp'          = @('--help')
        'help'         = @($subcommands | ForEach-Object { $_.Name })
    }

    $elements = @($commandAst.CommandElements | ForEach-Object { $_.Extent.Text })
    $completingSubcmd = ($elements.Count -eq 1) -or ($elements.Count -eq 2 -and $wordToComplete -ne '')

    if ($completingSubcmd) {
        $topChoices = @($subcommands) + @(
            @{ Name = '--help'; Desc = 'Show help' }
            @{ Name = '--version'; Desc = 'Show version' }
        )
        $topChoices | Where-Object { $_.Name -like "$wordToComplete*" } | ForEach-Object {
            [System.Management.Automation.CompletionResult]::new($_.Name, $_.Name, 'ParameterValue', $_.Desc)
        }
        return
    }

    $cmd = $elements[1]
    $prev = if ($wordToComplete -eq '' -and $elements.Count -ge 2) {
        $elements[$elements.Count - 1]
    } elseif ($elements.Count -ge 3) {
        $elements[$elements.Count - 2]
    } else {
        ''
    }

    $getEnumChoices = {
        param($flagName, $subcmd)
        switch ($flagName) {
            '--metric'    { return @('wall', 'rss', 'pareto') }
            '--mode'      { return @('auto', 'python', 'node', 'go', 'perf', 'sample', 'native', 'heaptrack') }
            '--theme'     { return @('auto', 'dark', 'light') }
            '--against'   { return @('best', 'baseline') }
            '--diff-from' { return @('baseline', 'best') }
            '--sort-by'   { return @('name', 'median', 'rss', 'timestamp', 'none') }
            '--sort' {
                if ($subcmd -eq 'snapshot-info') { return @('name', 'median', 'rss', 'timestamp', 'none') }
                return @('time', 'name', 'none')
            }
            '--format' {
                switch ($subcmd) {
                    'report'        { return @('md', 'markdown', 'json', 'svg', 'html', 'csv', 'sarif', 'junit') }
                    'compare'       { return @('text', 'json', 'md', 'markdown', 'csv', 'sarif', 'junit') }
                    'snapshot-diff' { return @('text', 'json', 'md', 'markdown', 'html', 'junit', 'sarif', 'csv', 'svg') }
                    'snapshot-info' { return @('text', 'json', 'md', 'markdown', 'csv') }
                    'suite'         { return @('text', 'json', 'md', 'markdown', 'csv', 'html', 'sarif', 'junit') }
                    'trend'         { return @('text', 'json', 'md', 'markdown', 'csv', 'html', 'sarif', 'junit') }
                    'profile-diff'  { return @('text', 'json', 'md', 'markdown', 'csv', 'html') }
                    'discover'      { return @('text', 'json', 'md', 'markdown', 'csv') }
                    'doctor'        { return @('text', 'json', 'md', 'markdown', 'csv') }
                    'diff'          { return @('patch', 'json', 'stat') }
                    default         { return @() }
                }
            }
            '--agent' {
                switch ($subcmd) {
                    'setup' { return @('all', 'claude', 'antigravity', 'cursor', 'gemini', 'codex') }
                    'run'   { return @('claude', 'codex', 'gemini', 'opencode', 'cmd') }
                    default { return @() }
                }
            }
            default { return @() }
        }
    }

    if ($wordToComplete -like '--*=*') {
        $parts = $wordToComplete -split '=', 2
        $flag = $parts[0]
        $val = $parts[1]
        $choices = & $getEnumChoices $flag $cmd
        if ($choices.Count -gt 0) {
            $choices | Where-Object { $_ -like "$val*" } | ForEach-Object {
                $full = "$flag=$_"
                [System.Management.Automation.CompletionResult]::new($full, $_, 'ParameterValue', $full)
            }
            return
        }
    }

    $prevChoices = & $getEnumChoices $prev $cmd
    if ($prevChoices.Count -gt 0) {
        $prevChoices | Where-Object { $_ -like "$wordToComplete*" } | ForEach-Object {
            [System.Management.Automation.CompletionResult]::new($_, $_, 'ParameterValue', $_)
        }
        return
    }

    if ($subcommandFlags.ContainsKey($cmd)) {
        $subcommandFlags[$cmd] | Where-Object { $_ -like "$wordToComplete*" } | ForEach-Object {
            [System.Management.Automation.CompletionResult]::new($_, $_, 'ParameterName', $_)
        }
    }
}
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_parse_accepts_known_shells_and_rejects_unknown() {
        assert_eq!(Shell::parse("bash").unwrap(), Shell::Bash);
        assert_eq!(Shell::parse("ZSH").unwrap(), Shell::Zsh);
        assert_eq!(Shell::parse(" fish ").unwrap(), Shell::Fish);
        assert_eq!(Shell::parse("powershell").unwrap(), Shell::PowerShell);
        assert_eq!(Shell::parse("PWSH").unwrap(), Shell::PowerShell);
        assert_eq!(Shell::Bash.name(), "bash");
        assert_eq!(Shell::Zsh.name(), "zsh");
        assert_eq!(Shell::Fish.name(), "fish");
        assert_eq!(Shell::PowerShell.name(), "powershell");
        assert!(Shell::parse("nushell").is_err());
        assert!(Shell::parse("").is_err());
    }

    #[test]
    fn all_shells_cover_subcommands_flags_and_enums() {
        let required_subcommands = [
            "init",
            "discover",
            "benchgen",
            "run",
            "profile",
            "profile-diff",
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
            "snapshot-diff",
            "snapshot-info",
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
        ];
        let required_enums = [
            "wall",
            "rss",
            "pareto",
            "auto",
            "python",
            "node",
            "go",
            "perf",
            "sample",
            "native",
            "heaptrack",
            "dark",
            "light",
            "claude",
            "codex",
            "cursor",
            "gemini",
            "antigravity",
            "all",
            "bash",
            "zsh",
            "fish",
            "powershell",
            "html",
            "csv",
            "sarif",
            "junit",
        ];
        let required_flags_tail = [
            "pairs",
            "warmup",
            "metric",
            "mode",
            "theme",
            "heap-track",
            "check-output",
            "fail-on-regression",
            "matrix",
            "git-refs",
            "save-snapshot",
            "baseline-snapshot",
            "label",
            "sort",
            "html",
            "sarif",
            "junit",
            "good",
            "bad",
            "threshold",
            "runs",
            "agent",
            "out",
            "json",
            "init",
            "force",
            "filter",
            "tag",
            "dry-run",
            "fail-fast",
            "save-snapshots",
            "min-delta",
            "inclusive",
            "min-effect-pct",
            "max-regression-pct",
            "max-rss-pct",
            "summary-csv",
            "summary",
            "sort-by",
            "list",
            "median",
            "timestamp",
            "timeout",
            "prepare",
            "cleanup",
        ];

        for shell in [Shell::Bash, Shell::Zsh, Shell::Fish, Shell::PowerShell] {
            let script = generate_completions(shell);
            assert!(!script.is_empty());
            for sub in required_subcommands {
                assert!(
                    script.contains(sub),
                    "{} completions missing subcommand '{sub}'",
                    shell.name()
                );
            }
            for en in required_enums {
                assert!(
                    script.contains(en),
                    "{} completions missing enum value '{en}'",
                    shell.name()
                );
            }
            for flag in required_flags_tail {
                assert!(
                    script.contains(flag),
                    "{} completions missing flag '{flag}'",
                    shell.name()
                );
            }
        }

        let ps = generate_completions(Shell::PowerShell);
        assert!(ps.contains("Register-ArgumentCompleter -Native -CommandName oa -ScriptBlock"));
        assert!(ps.contains("[System.Management.Automation.CompletionResult]::new"));
    }

    #[cfg(unix)]
    #[test]
    fn bash_completion_script_passes_bash_syntax_check() {
        if !crate::runner::command_exists("bash") {
            return;
        }
        let script = generate_completions(Shell::Bash);
        let tmp = std::env::temp_dir().join(format!("oa_comp_check_{}.bash", std::process::id()));
        std::fs::write(&tmp, &script).expect("write bash completion script");
        let out = std::process::Command::new("bash")
            .arg("-n")
            .arg(&tmp)
            .output()
            .expect("run bash -n");
        let _ = std::fs::remove_file(&tmp);
        assert!(
            out.status.success(),
            "bash -n failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    #[cfg(unix)]
    #[test]
    fn zsh_and_fish_completion_scripts_pass_syntax_checks_when_installed() {
        for (bin, shell, ext) in [("zsh", Shell::Zsh, "zsh"), ("fish", Shell::Fish, "fish")] {
            if !crate::runner::command_exists(bin) {
                continue;
            }
            let script = generate_completions(shell);
            let tmp =
                std::env::temp_dir().join(format!("oa_comp_check_{}.{ext}", std::process::id()));
            std::fs::write(&tmp, &script).expect("write completion script");
            let out = std::process::Command::new(bin)
                .arg("-n")
                .arg(&tmp)
                .output()
                .expect("run shell -n");
            let _ = std::fs::remove_file(&tmp);
            assert!(
                out.status.success(),
                "{bin} -n failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
    }
}
