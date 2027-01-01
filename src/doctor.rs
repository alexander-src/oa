use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::Serialize;

use crate::env_audit::{collect_env_audit, AuditSeverity, EnvAuditReport};
use crate::runner::{collect_host_info, command_exists, HostInfo};
use crate::session::{escape_csv_field, format_md_code_span};
use crate::setup::{codex_has_oa_mcp, discover_targets, AgentTarget};

#[derive(Debug, Clone, Serialize)]
pub struct CheckItem {
    pub name: String,
    pub available: bool,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct DoctorReport {
    pub version: String,
    pub host: HostInfo,
    pub checks: Vec<CheckItem>,
    pub agents: Vec<CheckItem>,
    pub env_audit: EnvAuditReport,
}

fn first_version_line(bin: &str, args: &[&str]) -> Option<String> {
    let out = Command::new(bin).args(args).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    let line = stdout
        .lines()
        .chain(stderr.lines())
        .map(str::trim)
        .find(|l| !l.is_empty())?;
    Some(line.to_string())
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
}

fn json_has_oa_mcp(content: &str) -> bool {
    let Ok(val) = serde_json::from_str::<serde_json::Value>(content) else {
        return false;
    };
    val.get("mcpServers")
        .and_then(serde_json::Value::as_object)
        .and_then(|servers| servers.get("oa"))
        .and_then(serde_json::Value::as_object)
        .is_some()
}

fn check_agent_config(target: &AgentTarget) -> CheckItem {
    let cfg_configured = fs::read_to_string(&target.config_path)
        .map(|s| {
            if target.is_toml {
                codex_has_oa_mcp(&s)
            } else {
                json_has_oa_mcp(&s)
            }
        })
        .unwrap_or(false);
    let skill_present = target.skill_path.exists();
    let detected = target.detect_dir.exists() || target.config_path.exists();
    let detail = if cfg_configured && skill_present {
        format!(
            "MCP + SKILL.md configured ({})",
            target.config_path.display()
        )
    } else if cfg_configured {
        format!(
            "MCP configured; run `oa setup` for SKILL.md ({})",
            target.config_path.display()
        )
    } else if detected {
        format!(
            "detected, not configured yet (run `oa setup --agent {}`)",
            target.id
        )
    } else {
        "not installed".to_string()
    };
    CheckItem {
        name: target.id.to_string(),
        available: cfg_configured,
        detail,
    }
}

/// Checks MCP and `SKILL.md` configuration status for all supported coding agents under `home`.
pub fn check_agents_in(home: &Path) -> Vec<CheckItem> {
    discover_targets(home)
        .iter()
        .map(check_agent_config)
        .collect()
}

/// Inspects local host tooling, profiler backends, RSS sampling, and agent configs.
pub fn run_doctor() -> DoctorReport {
    let host = collect_host_info();
    let mut checks = Vec::new();

    // Git
    if let Some(ver) = first_version_line("git", &["--version"]) {
        checks.push(CheckItem {
            name: "git".to_string(),
            available: true,
            detail: ver,
        });
    } else {
        checks.push(CheckItem {
            name: "git".to_string(),
            available: false,
            detail: "git not found on PATH (required for shadow worktrees)".to_string(),
        });
    }

    // Python profiler
    let py = first_version_line("python3", &["--version"])
        .or_else(|| first_version_line("python", &["--version"]));
    checks.push(CheckItem {
        name: "python:cProfile+tracemalloc".to_string(),
        available: py.is_some(),
        detail: py.unwrap_or_else(|| "python3/python not found on PATH".to_string()),
    });

    // Node.js V8 profiler
    let node = first_version_line("node", &["--version"]);
    checks.push(CheckItem {
        name: "node:v8-cpu-prof".to_string(),
        available: node.is_some(),
        detail: node
            .map(|v| format!("Node.js {v}"))
            .unwrap_or_else(|| "node not found on PATH".to_string()),
    });

    // Go pprof profiler
    let go = first_version_line("go", &["version"]);
    checks.push(CheckItem {
        name: "go:pprof".to_string(),
        available: go.is_some(),
        detail: go.unwrap_or_else(|| "go not found on PATH".to_string()),
    });

    // Rust / Cargo toolchain
    let cargo = first_version_line("cargo", &["--version"]);
    checks.push(CheckItem {
        name: "rust:cargo".to_string(),
        available: cargo.is_some(),
        detail: cargo.unwrap_or_else(|| "cargo not found on PATH".to_string()),
    });

    // OS native profiler
    #[cfg(target_os = "linux")]
    {
        let has_perf = command_exists("perf");
        let paranoid = fs::read_to_string("/proc/sys/kernel/perf_event_paranoid")
            .ok()
            .and_then(|s| s.trim().parse::<i32>().ok());
        let detail = match (has_perf, paranoid) {
            (true, Some(p)) if p <= 1 => format!("perf ready (perf_event_paranoid={p})"),
            (true, Some(p)) => format!(
                "perf ready with automatic rootless :u user-space counters (perf_event_paranoid={p})"
            ),
            (true, None) => "perf found on PATH".to_string(),
            (false, _) => "perf not installed (install linux-tools / perf for native symbol hotspots)"
                .to_string(),
        };
        checks.push(CheckItem {
            name: "linux:perf".to_string(),
            available: has_perf,
            detail,
        });

        let has_taskset = command_exists("taskset");
        checks.push(CheckItem {
            name: "cpu-pinning".to_string(),
            available: has_taskset,
            detail: if has_taskset {
                "taskset available (--pin-core enabled)".to_string()
            } else {
                "taskset not found (util-linux)".to_string()
            },
        });

        let cc = crate::heaptrack::detect_c_compiler();
        let has_a2l = command_exists("addr2line");
        checks.push(CheckItem {
            name: "linux:heaptrack".to_string(),
            available: cc.is_some(),
            detail: match (cc, has_a2l) {
                (Some(c), true) => format!(
                    "{c} + addr2line available (--heap-track live peak-heap file:line enabled)"
                ),
                (Some(c), false) => format!(
                    "{c} available (--heap-track enabled; install binutils addr2line for file:line)"
                ),
                (None, _) => "no C compiler (cc/gcc/clang) found for --heap-track".to_string(),
            },
        });

        let pahole_ver = first_version_line("pahole", &["--version"]);
        let has_pahole = pahole_ver.is_some() || command_exists("pahole");
        checks.push(CheckItem {
            name: "linux:pahole".to_string(),
            available: has_pahole,
            detail: match pahole_ver {
                Some(v) => format!("{v} (struct-padding DWARF layout inspection enabled)"),
                None if has_pahole => {
                    "pahole found on PATH (struct-padding DWARF layout inspection enabled)"
                        .to_string()
                }
                None => "pahole not found (optional: install dwarves for struct-padding analysis)"
                    .to_string(),
            },
        });
    }

    #[cfg(target_os = "macos")]
    {
        let has_sample = command_exists("sample");
        checks.push(CheckItem {
            name: "macos:sample".to_string(),
            available: has_sample,
            detail: if has_sample {
                "/usr/bin/sample available".to_string()
            } else {
                "sample not found (install Xcode Command Line Tools)".to_string()
            },
        });
    }

    // Peak RSS (--metric rss)
    #[cfg(target_os = "linux")]
    {
        let has_gnu_time = crate::runner::has_gnu_time();
        let has_py = command_exists("python3");
        let detail = if has_gnu_time {
            "GNU /usr/bin/time available (--metric rss enabled)".to_string()
        } else if has_py {
            "python3 resource.getrusage fallback available (--metric rss enabled)".to_string()
        } else {
            "install GNU time or python3 to enable --metric rss".to_string()
        };
        checks.push(CheckItem {
            name: "metric:rss".to_string(),
            available: has_gnu_time || has_py,
            detail,
        });
    }
    #[cfg(target_os = "macos")]
    {
        let has_time = std::path::Path::new("/usr/bin/time").exists();
        checks.push(CheckItem {
            name: "metric:rss".to_string(),
            available: has_time,
            detail: if has_time {
                "/usr/bin/time -l available (--metric rss enabled)".to_string()
            } else {
                "/usr/bin/time not found".to_string()
            },
        });
    }
    #[cfg(windows)]
    {
        let has_py = command_exists("python") || command_exists("python3");
        checks.push(CheckItem {
            name: "metric:rss".to_string(),
            available: has_py,
            detail: if has_py {
                "Win32 K32GetProcessMemoryInfo / JobObject wrapper available (--metric rss enabled)"
                    .to_string()
            } else {
                "install Python (python on PATH) to enable Windows --metric rss".to_string()
            },
        });
    }

    let agents = home_dir()
        .map(|home| check_agents_in(&home))
        .unwrap_or_default();
    let env_audit = collect_env_audit();

    DoctorReport {
        version: env!("CARGO_PKG_VERSION").to_string(),
        host,
        checks,
        agents,
        env_audit,
    }
}

/// Output format for `oa doctor`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DoctorFormat {
    Text,
    Json,
    Markdown,
    Csv,
}

impl DoctorFormat {
    pub fn parse_str(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "text" | "table" => Ok(Self::Text),
            "json" => Ok(Self::Json),
            "md" | "markdown" => Ok(Self::Markdown),
            "csv" => Ok(Self::Csv),
            other => Err(format!(
                "invalid --format '{other}' for doctor: expected text, json, md, markdown, or csv"
            )),
        }
    }
}

fn md_table_cell(raw: &str) -> String {
    raw.replace('|', "\\|").replace(['\r', '\n'], " ")
}

/// Renders an `oa doctor` report in human-readable plain text.
pub fn render_doctor_text(rep: &DoctorReport) -> String {
    let mut out = String::with_capacity(1024);
    let _ = writeln!(
        out,
        "oa {} doctor ({} {} | {}, {} CPUs)",
        rep.version, rep.host.os, rep.host.arch, rep.host.cpu_model, rep.host.logical_cpus
    );
    out.push_str("\nTooling & profilers:\n");
    for c in &rep.checks {
        let mark = if c.available { "ok" } else { "--" };
        let _ = writeln!(out, "  [{mark}] {:<28} {}", c.name, c.detail);
    }
    out.push_str("\nCoding agents:\n");
    for a in &rep.agents {
        let mark = if a.available { "ok" } else { "--" };
        let _ = writeln!(out, "  [{mark}] {:<14} {}", a.name, a.detail);
    }
    let _ = writeln!(
        out,
        "\nEnvironment stability audit ({}):",
        if rep.env_audit.stable {
            "stable"
        } else {
            "warnings detected"
        }
    );
    for f in &rep.env_audit.findings {
        let mark = match f.severity {
            AuditSeverity::Ok => "ok",
            AuditSeverity::Warning => "warn",
            AuditSeverity::Info => "info",
        };
        let _ = writeln!(out, "  [{mark:<4}] {:<18} {}", f.check, f.message);
    }
    out
}

/// Renders an `oa doctor` report as GitHub-Flavored Markdown.
pub fn render_doctor_markdown(rep: &DoctorReport) -> String {
    let mut out = String::with_capacity(1536);
    let _ = writeln!(out, "### oa {} doctor\n", md_table_cell(&rep.version));
    let _ = writeln!(
        out,
        "- Host: `{}` `{}` | {} ({} CPUs)",
        md_table_cell(&rep.host.os),
        md_table_cell(&rep.host.arch),
        format_md_code_span(&rep.host.cpu_model, false),
        rep.host.logical_cpus
    );
    let _ = writeln!(
        out,
        "- Environment: `{}`\n",
        if rep.env_audit.stable {
            "stable"
        } else {
            "warnings detected"
        }
    );

    out.push_str("#### Tooling & Profilers\n\n| Check | Status | Detail |\n| --- | --- | --- |\n");
    for c in &rep.checks {
        let _ = writeln!(
            out,
            "| {} | `{}` | {} |",
            format_md_code_span(&c.name, true),
            if c.available { "ok" } else { "missing" },
            md_table_cell(&c.detail)
        );
    }

    out.push_str("\n#### Coding Agents\n\n| Agent | Status | Detail |\n| --- | --- | --- |\n");
    for a in &rep.agents {
        let _ = writeln!(
            out,
            "| {} | `{}` | {} |",
            format_md_code_span(&a.name, true),
            if a.available { "ok" } else { "not configured" },
            md_table_cell(&a.detail)
        );
    }

    out.push_str(
        "\n#### Environment Stability\n\n| Check | Severity | Message |\n| --- | --- | --- |\n",
    );
    for f in &rep.env_audit.findings {
        let sev = match f.severity {
            AuditSeverity::Ok => "ok",
            AuditSeverity::Warning => "warn",
            AuditSeverity::Info => "info",
        };
        let _ = writeln!(
            out,
            "| {} | `{sev}` | {} |",
            format_md_code_span(&f.check, true),
            md_table_cell(&f.message)
        );
    }
    out
}

/// Renders an `oa doctor` report as strict RFC 4180 CSV (`section,name,status,available,detail`).
pub fn render_doctor_csv(rep: &DoctorReport) -> String {
    let mut out = String::with_capacity(1024);
    out.push_str("section,name,status,available,detail\n");
    for c in &rep.checks {
        let status = if c.available { "ok" } else { "missing" };
        let _ = writeln!(
            out,
            "check,{},{},{},{}",
            escape_csv_field(&c.name),
            status,
            c.available,
            escape_csv_field(&c.detail)
        );
    }
    for a in &rep.agents {
        let status = if a.available { "ok" } else { "not_configured" };
        let _ = writeln!(
            out,
            "agent,{},{},{},{}",
            escape_csv_field(&a.name),
            status,
            a.available,
            escape_csv_field(&a.detail)
        );
    }
    for f in &rep.env_audit.findings {
        let (status, ok) = match f.severity {
            AuditSeverity::Ok => ("ok", true),
            AuditSeverity::Warning => ("warn", false),
            AuditSeverity::Info => ("info", true),
        };
        let _ = writeln!(
            out,
            "env,{},{},{},{}",
            escape_csv_field(&f.check),
            status,
            ok,
            escape_csv_field(&f.message)
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::setup::run_setup_in;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

    struct TempHome {
        path: PathBuf,
    }

    impl TempHome {
        fn new(label: &str) -> Self {
            let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "oa_doctor_test_{label}_{}_{}",
                std::process::id(),
                seq
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).expect("create temp home");
            Self { path }
        }

        fn join(&self, parts: &[&str]) -> PathBuf {
            parts.iter().fold(self.path.clone(), |acc, p| acc.join(p))
        }
    }

    impl Drop for TempHome {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn find_agent<'a>(agents: &'a [CheckItem], name: &str) -> &'a CheckItem {
        agents
            .iter()
            .find(|a| a.name == name)
            .unwrap_or_else(|| panic!("missing agent '{name}' in doctor output"))
    }

    #[test]
    fn empty_home_reports_all_agents_not_installed_without_claude_false_positive() {
        let home = TempHome::new("empty_home");
        let agents = check_agents_in(&home.path);
        assert_eq!(agents.len(), 5);
        for item in &agents {
            assert!(
                !item.available,
                "agent {} should not be available",
                item.name
            );
            assert_eq!(
                item.detail, "not installed",
                "agent {} should be 'not installed' on empty home",
                item.name
            );
        }
    }

    #[test]
    fn claude_detect_dir_and_config_detection_match_setup() {
        let home = TempHome::new("claude_detect");
        fs::create_dir_all(home.join(&[".claude"])).unwrap();

        let agents = check_agents_in(&home.path);
        let claude = find_agent(&agents, "claude");
        assert!(!claude.available);
        assert!(
            claude
                .detail
                .contains("detected, not configured yet (run `oa setup --agent claude`)"),
            "unexpected claude detail: {}",
            claude.detail
        );
        for other in ["antigravity", "cursor", "gemini", "codex"] {
            assert_eq!(find_agent(&agents, other).detail, "not installed");
        }
    }

    #[test]
    fn json_config_requires_mcp_servers_oa_object_not_raw_substring() {
        let home = TempHome::new("json_parse");
        fs::create_dir_all(home.join(&[".claude"])).unwrap();
        fs::write(
            home.join(&[".claude.json"]),
            r#"{"projects":{"/work/oa":{"name":"oa"}},"mcpServers":{"other":{"command":"oa"}}}"#,
        )
        .unwrap();

        fs::create_dir_all(home.join(&[".cursor"])).unwrap();
        fs::write(
            home.join(&[".cursor", "mcp.json"]),
            r#"{"mcpServers":{"oa":null}}"#,
        )
        .unwrap();

        fs::create_dir_all(home.join(&[".gemini"])).unwrap();
        fs::write(
            home.join(&[".gemini", "settings.json"]),
            r#"{ invalid json with "oa" }"#,
        )
        .unwrap();

        let agents = check_agents_in(&home.path);
        for name in ["claude", "cursor", "gemini"] {
            let item = find_agent(&agents, name);
            assert!(
                !item.available,
                "agent {name} should not match non-mcpServers.oa JSON"
            );
            assert!(
                item.detail.contains("detected, not configured yet"),
                "unexpected detail for {name}: {}",
                item.detail
            );
        }
    }

    #[test]
    fn codex_ignores_commented_header_and_string_literals() {
        let home = TempHome::new("codex_comment");
        fs::create_dir_all(home.join(&[".codex"])).unwrap();
        fs::write(
            home.join(&[".codex", "config.toml"]),
            "\
# [mcp_servers.oa]
# command = \"/old/oa\"

[other]
note = \"[mcp_servers.oa]\"
block = \"\"\"
[mcp_servers.oa]
\"\"\"

[mcp_servers.oa_other]
command = \"/usr/bin/other\"
",
        )
        .unwrap();

        let agents = check_agents_in(&home.path);
        let codex = find_agent(&agents, "codex");
        assert!(!codex.available);
        assert!(
            codex
                .detail
                .contains("detected, not configured yet (run `oa setup --agent codex`)"),
            "unexpected codex detail: {}",
            codex.detail
        );
    }

    #[test]
    fn setup_and_doctor_have_full_parity_for_all_five_agents() {
        let home = TempHome::new("full_parity");
        for dir in [
            &[".claude"][..],
            &[".gemini", "antigravity"][..],
            &[".cursor"][..],
            &[".gemini"][..],
            &[".codex"][..],
        ] {
            fs::create_dir_all(home.join(dir)).unwrap();
        }

        let actions =
            run_setup_in(&home.path, "/usr/local/bin/oa", "all", false).expect("setup all");
        assert_eq!(actions.len(), 5);

        let agents = check_agents_in(&home.path);
        assert_eq!(agents.len(), 5);
        for item in &agents {
            assert!(item.available, "agent {} should be available", item.name);
            assert!(
                item.detail.starts_with("MCP + SKILL.md configured ("),
                "agent {} detail should confirm MCP + SKILL.md: {}",
                item.name,
                item.detail
            );
        }
    }

    #[test]
    fn mcp_without_skill_prompts_for_skill_setup() {
        let home = TempHome::new("mcp_only");
        fs::create_dir_all(home.join(&[".cursor"])).unwrap();
        fs::write(
            home.join(&[".cursor", "mcp.json"]),
            r#"{"mcpServers":{"oa":{"command":"/bin/oa","args":["mcp"]}}}"#,
        )
        .unwrap();

        fs::create_dir_all(home.join(&[".codex"])).unwrap();
        fs::write(
            home.join(&[".codex", "config.toml"]),
            "[mcp_servers.oa]\ncommand = \"/bin/oa\"\nargs = [\"mcp\"]\n",
        )
        .unwrap();

        let agents = check_agents_in(&home.path);
        for name in ["cursor", "codex"] {
            let item = find_agent(&agents, name);
            assert!(item.available, "{name} should be available");
            assert!(
                item.detail.contains("run `oa setup` for SKILL.md"),
                "unexpected detail for {name}: {}",
                item.detail
            );
        }
    }

    #[test]
    fn run_doctor_populates_expected_checks_and_valid_json_schema() {
        let rep = run_doctor();
        let val = serde_json::to_value(&rep).expect("serialize doctor report");

        assert_eq!(val["version"], env!("CARGO_PKG_VERSION"));
        assert!(val["host"]["os"].is_string());
        assert!(val["host"]["arch"].is_string());
        assert!(val["host"]["cpu_model"].is_string());
        assert!(val["host"]["logical_cpus"].as_u64().unwrap_or(0) >= 1);

        let checks = val["checks"].as_array().expect("checks array");
        let mut names = std::collections::BTreeSet::new();
        for c in checks {
            let name = c["name"].as_str().expect("check name string");
            assert!(!name.is_empty());
            assert!(c["available"].is_boolean());
            assert!(!c["detail"].as_str().unwrap_or("").is_empty());
            assert!(
                names.insert(name.to_string()),
                "duplicate doctor check name '{name}'"
            );
        }

        for required in [
            "git",
            "python:cProfile+tracemalloc",
            "node:v8-cpu-prof",
            "go:pprof",
            "rust:cargo",
            "metric:rss",
        ] {
            assert!(
                names.contains(required),
                "missing check '{required}' in doctor checks: {names:?}"
            );
        }

        let cargo_check = rep
            .checks
            .iter()
            .find(|c| c.name == "rust:cargo")
            .expect("rust:cargo check present");
        assert!(
            cargo_check.available,
            "cargo should be available during test"
        );
        assert!(
            cargo_check.detail.starts_with("cargo "),
            "unexpected rust:cargo detail: {}",
            cargo_check.detail
        );

        #[cfg(target_os = "linux")]
        for linux_check in [
            "linux:perf",
            "cpu-pinning",
            "linux:heaptrack",
            "linux:pahole",
        ] {
            assert!(
                names.contains(linux_check),
                "missing Linux check '{linux_check}' in {names:?}"
            );
        }

        #[cfg(target_os = "macos")]
        assert!(names.contains("macos:sample"));
    }

    #[test]
    fn doctor_format_renders_text_markdown_and_csv() {
        let rep = run_doctor();
        assert_eq!(DoctorFormat::parse_str("md"), Ok(DoctorFormat::Markdown));
        assert_eq!(DoctorFormat::parse_str("CSV"), Ok(DoctorFormat::Csv));
        assert!(DoctorFormat::parse_str("xml").is_err());

        let text = render_doctor_text(&rep);
        assert!(text.contains("Tooling & profilers:"));
        assert!(text.contains("rust:cargo"));

        let md = render_doctor_markdown(&rep);
        assert!(md.contains("#### Tooling & Profilers"));
        assert!(md.contains("| `rust:cargo` | `ok` |"));

        let csv = render_doctor_csv(&rep);
        assert!(csv.starts_with("section,name,status,available,detail\n"));
        assert!(csv.contains("check,rust:cargo,ok,true,"));
    }
}
