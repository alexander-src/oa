use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

/// Severity classification for a host environment stability finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuditSeverity {
    Ok,
    Warning,
    Info,
}

/// Single diagnostic finding from the host environment stability audit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnvAuditFinding {
    pub check: String,
    pub severity: AuditSeverity,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
}

/// Structured host environment stability and reproducibility audit report.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnvAuditReport {
    pub stable: bool,
    pub findings: Vec<EnvAuditFinding>,
    #[serde(default)]
    pub warnings: Vec<String>,
}

/// Raw injectable system inputs for deterministic, cross-platform environment auditing.
#[derive(Debug, Clone, Default)]
pub struct EnvAuditInputs {
    pub logical_cpus: usize,
    pub cpu_governors: Vec<String>,
    pub intel_no_turbo: Option<String>,
    pub cpufreq_boost: Option<String>,
    pub proc_loadavg: Option<String>,
    pub proc_meminfo: Option<String>,
    pub proc_cpuinfo: Option<String>,
    pub dmi_hint: Option<String>,
    pub ci_env: Option<String>,
    pub in_container: bool,
}

/// Minimum available memory headroom in KiB before emitting a warning (512 MiB).
const MIN_MEM_AVAILABLE_KIB: u64 = 512 * 1024;

/// Minimum available memory share of total RAM before emitting a warning (10%).
const MIN_MEM_AVAILABLE_RATIO: f64 = 0.10;

/// Load average threshold as a fraction of logical CPU cores (70%).
const MAX_LOAD_PER_CORE: f64 = 0.70;

fn parse_loadavg_1m(raw: &str) -> Option<f64> {
    let first = raw.split_whitespace().next()?;
    let val = first.parse::<f64>().ok()?;
    if val.is_finite() && val >= 0.0 {
        Some(val)
    } else {
        None
    }
}

fn parse_meminfo_kib(raw: &str) -> Option<(u64, u64)> {
    let mut mem_total: Option<u64> = None;
    let mut mem_available: Option<u64> = None;
    let mut mem_free: Option<u64> = None;

    for line in raw.lines() {
        let Some((key, rest)) = line.split_once(':') else {
            continue;
        };
        let Some(num_str) = rest.split_whitespace().next() else {
            continue;
        };
        let Ok(val) = num_str.parse::<u64>() else {
            continue;
        };
        match key.trim() {
            "MemTotal" => mem_total = Some(val),
            "MemAvailable" => mem_available = Some(val),
            "MemFree" => mem_free = Some(val),
            _ => {}
        }
    }

    let total = mem_total?;
    let avail = mem_available.or(mem_free)?;
    Some((total, avail))
}

fn cpuinfo_has_hypervisor_flag(raw: &str) -> bool {
    for line in raw.lines() {
        let Some((key, val)) = line.split_once(':') else {
            continue;
        };
        let key_trimmed = key.trim();
        if (key_trimmed.eq_ignore_ascii_case("flags")
            || key_trimmed.eq_ignore_ascii_case("features"))
            && val.split_whitespace().any(|tok| tok == "hypervisor")
        {
            return true;
        }
    }
    false
}

fn detect_dmi_virtualizer(raw: &str) -> Option<&'static str> {
    let lower = raw.to_ascii_lowercase();
    for (needle, label) in [
        ("kvm", "KVM"),
        ("qemu", "QEMU"),
        ("vmware", "VMware"),
        ("virtualbox", "VirtualBox"),
        ("hyper-v", "Hyper-V"),
        ("microsoft corporation", "Hyper-V"),
        ("xen", "Xen"),
        ("amazon ec2", "AWS EC2"),
        ("google compute engine", "GCP"),
        ("bochs", "Bochs"),
        ("parallels", "Parallels"),
    ] {
        if lower.contains(needle) {
            return Some(label);
        }
    }
    None
}

/// Evaluates host benchmarking stability from structured raw probe inputs.
pub fn evaluate_env_audit(inputs: &EnvAuditInputs) -> EnvAuditReport {
    let mut findings = Vec::new();
    let mut warnings = Vec::new();

    // 1. CPU scaling governors
    let normalized_govs: Vec<String> = inputs
        .cpu_governors
        .iter()
        .map(|g| g.trim().to_ascii_lowercase())
        .filter(|g| !g.is_empty())
        .collect();
    if !normalized_govs.is_empty() {
        let unique: BTreeSet<&str> = normalized_govs.iter().map(String::as_str).collect();
        let cpu_count = normalized_govs.len();
        if unique.len() > 1 {
            let joined = unique.into_iter().collect::<Vec<_>>().join(", ");
            let msg = format!(
                "mixed CPU scaling governors across {cpu_count} CPUs ({joined}); pin cores with --pin-core or set all CPUs to 'performance'"
            );
            warnings.push(msg.clone());
            findings.push(EnvAuditFinding {
                check: "cpu_governor".to_string(),
                severity: AuditSeverity::Warning,
                message: msg,
                value: Some(joined),
            });
        } else if let Some(&gov) = unique.iter().next() {
            if gov == "performance" {
                findings.push(EnvAuditFinding {
                    check: "cpu_governor".to_string(),
                    severity: AuditSeverity::Ok,
                    message: format!("all {cpu_count} CPUs using 'performance' scaling governor"),
                    value: Some(gov.to_string()),
                });
            } else {
                let msg = format!(
                    "CPU scaling governor is '{gov}' ({cpu_count} CPUs); frequency scaling can add variance (consider 'performance' governor or --pin-core)"
                );
                warnings.push(msg.clone());
                findings.push(EnvAuditFinding {
                    check: "cpu_governor".to_string(),
                    severity: AuditSeverity::Warning,
                    message: msg,
                    value: Some(gov.to_string()),
                });
            }
        }
    }

    // 2. Turbo / frequency boost state
    let mut checked_boost = false;
    if let Some(ref raw) = inputs.intel_no_turbo {
        match raw.trim() {
            "0" => {
                checked_boost = true;
                let msg = "Intel Turbo Boost is enabled (intel_pstate/no_turbo=0); thermal throttling may cause latency drift".to_string();
                warnings.push(msg.clone());
                findings.push(EnvAuditFinding {
                    check: "turbo_boost".to_string(),
                    severity: AuditSeverity::Warning,
                    message: msg,
                    value: Some("enabled (intel_pstate/no_turbo=0)".to_string()),
                });
            }
            "1" => {
                checked_boost = true;
                findings.push(EnvAuditFinding {
                    check: "turbo_boost".to_string(),
                    severity: AuditSeverity::Ok,
                    message: "Intel Turbo Boost disabled (intel_pstate/no_turbo=1)".to_string(),
                    value: Some("disabled".to_string()),
                });
            }
            _ => {}
        }
    }
    if !checked_boost {
        if let Some(ref raw) = inputs.cpufreq_boost {
            match raw.trim() {
                "1" => {
                    let msg = "CPU frequency boost is enabled (cpufreq/boost=1); thermal drift may affect long runs".to_string();
                    warnings.push(msg.clone());
                    findings.push(EnvAuditFinding {
                        check: "turbo_boost".to_string(),
                        severity: AuditSeverity::Warning,
                        message: msg,
                        value: Some("enabled (cpufreq/boost=1)".to_string()),
                    });
                }
                "0" => {
                    findings.push(EnvAuditFinding {
                        check: "turbo_boost".to_string(),
                        severity: AuditSeverity::Ok,
                        message: "CPU frequency boost disabled (cpufreq/boost=0)".to_string(),
                        value: Some("disabled".to_string()),
                    });
                }
                _ => {}
            }
        }
    }

    // 3. Host 1-minute load average vs logical CPU count
    if let Some(ref raw) = inputs.proc_loadavg {
        if let Some(load1) = parse_loadavg_1m(raw) {
            let cores = inputs.logical_cpus.max(1);
            let threshold = MAX_LOAD_PER_CORE * cores as f64;
            let value_str = format!("{load1:.2} / {cores} CPUs");
            if load1 > threshold {
                let msg = format!(
                    "high host load average: 1m load {load1:.2} exceeds 70% of {cores} logical CPUs (threshold {threshold:.2}); background activity may add noise"
                );
                warnings.push(msg.clone());
                findings.push(EnvAuditFinding {
                    check: "load_average".to_string(),
                    severity: AuditSeverity::Warning,
                    message: msg,
                    value: Some(value_str),
                });
            } else {
                findings.push(EnvAuditFinding {
                    check: "load_average".to_string(),
                    severity: AuditSeverity::Ok,
                    message: format!("host 1m load average {load1:.2} across {cores} logical CPUs"),
                    value: Some(value_str),
                });
            }
        }
    }

    // 4. Available memory headroom
    if let Some(ref raw) = inputs.proc_meminfo {
        if let Some((total_kib, avail_kib)) = parse_meminfo_kib(raw) {
            if total_kib > 0 {
                let total_mib = total_kib as f64 / 1024.0;
                let avail_mib = avail_kib as f64 / 1024.0;
                let ratio = (avail_kib as f64 / total_kib as f64).clamp(0.0, 1.0);
                let pct = ratio * 100.0;
                let value_str = format!("{avail_mib:.0} / {total_mib:.0} MiB ({pct:.1}%)");
                if avail_kib < MIN_MEM_AVAILABLE_KIB || ratio < MIN_MEM_AVAILABLE_RATIO {
                    let msg = format!(
                        "tight available memory headroom: {avail_mib:.0} MiB available of {total_mib:.0} MiB ({pct:.1}%); memory pressure or swap may skew latency and RSS"
                    );
                    warnings.push(msg.clone());
                    findings.push(EnvAuditFinding {
                        check: "memory_headroom".to_string(),
                        severity: AuditSeverity::Warning,
                        message: msg,
                        value: Some(value_str),
                    });
                } else {
                    findings.push(EnvAuditFinding {
                        check: "memory_headroom".to_string(),
                        severity: AuditSeverity::Ok,
                        message: format!(
                            "available memory headroom: {avail_mib:.0} MiB of {total_mib:.0} MiB ({pct:.1}%)"
                        ),
                        value: Some(value_str),
                    });
                }
            }
        }
    }

    // 5. Virtualized / CI / container environment hints
    let mut env_tags: Vec<String> = Vec::new();
    if let Some(ref ci) = inputs.ci_env {
        let trimmed = ci.trim();
        if !trimmed.is_empty() {
            env_tags.push(format!("CI={trimmed}"));
        }
    }
    if inputs.in_container {
        env_tags.push("container".to_string());
    }
    if let Some(ref cpuinfo) = inputs.proc_cpuinfo {
        if cpuinfo_has_hypervisor_flag(cpuinfo) {
            env_tags.push("hypervisor".to_string());
        }
    }
    if let Some(ref dmi) = inputs.dmi_hint {
        if let Some(virt) = detect_dmi_virtualizer(dmi) {
            if !env_tags.iter().any(|t| t.eq_ignore_ascii_case(virt)) {
                env_tags.push(virt.to_string());
            }
        }
    }

    if !env_tags.is_empty() {
        let joined = env_tags.join(", ");
        let msg = format!(
            "shared/virtualized environment detected ({joined}); noisy neighbors can inflate variance (use interleaved A/B pairs and higher --pairs)"
        );
        warnings.push(msg.clone());
        findings.push(EnvAuditFinding {
            check: "virtualization".to_string(),
            severity: AuditSeverity::Warning,
            message: msg,
            value: Some(joined),
        });
    } else {
        findings.push(EnvAuditFinding {
            check: "virtualization".to_string(),
            severity: AuditSeverity::Ok,
            message: "no CI, container, or hypervisor markers detected".to_string(),
            value: Some("bare-metal/local".to_string()),
        });
    }

    let stable = warnings.is_empty();
    EnvAuditReport {
        stable,
        findings,
        warnings,
    }
}

fn is_cpu_dir_name(name: &str) -> bool {
    match name.strip_prefix("cpu") {
        Some(rest) if !rest.is_empty() => rest.bytes().all(|b| b.is_ascii_digit()),
        _ => false,
    }
}

fn is_truthy_env(val: &str) -> bool {
    let trimmed = val.trim();
    !trimmed.is_empty()
        && !trimmed.eq_ignore_ascii_case("0")
        && !trimmed.eq_ignore_ascii_case("false")
        && !trimmed.eq_ignore_ascii_case("no")
}

fn detect_ci_env() -> Option<String> {
    for key in [
        "GITHUB_ACTIONS",
        "GITLAB_CI",
        "BUILDKITE",
        "CIRCLECI",
        "TRAVIS",
        "TF_BUILD",
        "JENKINS_URL",
        "CI",
    ] {
        if let Ok(val) = std::env::var(key) {
            if is_truthy_env(&val) {
                return Some(key.to_string());
            }
        }
    }
    None
}

/// Collects host environment stability probes from explicit `/sys` and `/proc` root paths.
///
/// Exposed for deterministic filesystem-fixture testing across all operating systems.
pub fn collect_env_audit_from_paths(
    sys_root: &Path,
    proc_root: &Path,
    logical_cpus: usize,
    ci_env: Option<String>,
    in_container: bool,
) -> EnvAuditReport {
    let mut cpu_governors = Vec::new();
    let cpu_root = sys_root.join("devices").join("system").join("cpu");
    if let Ok(entries) = fs::read_dir(&cpu_root) {
        let mut cpu_dirs: Vec<(String, std::path::PathBuf)> = entries
            .flatten()
            .filter_map(|e| {
                let name = e.file_name().to_string_lossy().into_owned();
                if is_cpu_dir_name(&name) {
                    Some((name, e.path()))
                } else {
                    None
                }
            })
            .collect();
        cpu_dirs.sort_by(|a, b| a.0.cmp(&b.0));
        for (_, dir) in cpu_dirs {
            let gov_path = dir.join("cpufreq").join("scaling_governor");
            if let Ok(gov) = fs::read_to_string(&gov_path) {
                let trimmed = gov.trim();
                if !trimmed.is_empty() {
                    cpu_governors.push(trimmed.to_string());
                }
            }
        }
    }

    let intel_no_turbo = fs::read_to_string(cpu_root.join("intel_pstate").join("no_turbo")).ok();
    let cpufreq_boost = fs::read_to_string(cpu_root.join("cpufreq").join("boost")).ok();
    let proc_loadavg = fs::read_to_string(proc_root.join("loadavg")).ok();
    let proc_meminfo = fs::read_to_string(proc_root.join("meminfo")).ok();
    let proc_cpuinfo = fs::read_to_string(proc_root.join("cpuinfo")).ok();

    let dmi_dir = sys_root.join("class").join("dmi").join("id");
    let mut dmi_parts = Vec::new();
    for file in ["sys_vendor", "product_name"] {
        if let Ok(s) = fs::read_to_string(dmi_dir.join(file)) {
            let t = s.trim();
            if !t.is_empty() {
                dmi_parts.push(t.to_string());
            }
        }
    }
    let dmi_hint = if dmi_parts.is_empty() {
        None
    } else {
        Some(dmi_parts.join(" "))
    };

    evaluate_env_audit(&EnvAuditInputs {
        logical_cpus,
        cpu_governors,
        intel_no_turbo,
        cpufreq_boost,
        proc_loadavg,
        proc_meminfo,
        proc_cpuinfo,
        dmi_hint,
        ci_env,
        in_container,
    })
}

/// Runs a best-effort cross-platform host environment stability audit.
pub fn collect_env_audit() -> EnvAuditReport {
    let logical_cpus = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1);
    let ci_env = detect_ci_env();

    #[cfg(target_os = "linux")]
    {
        let in_container =
            Path::new("/.dockerenv").exists() || Path::new("/run/.containerenv").exists();
        collect_env_audit_from_paths(
            Path::new("/sys"),
            Path::new("/proc"),
            logical_cpus,
            ci_env,
            in_container,
        )
    }

    #[cfg(not(target_os = "linux"))]
    {
        evaluate_env_audit(&EnvAuditInputs {
            logical_cpus,
            ci_env,
            ..Default::default()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static AUDIT_TEST_SEQ: AtomicU64 = AtomicU64::new(0);

    #[test]
    fn stable_bare_metal_host_reports_zero_warnings() {
        let rep = evaluate_env_audit(&EnvAuditInputs {
            logical_cpus: 8,
            cpu_governors: vec!["performance".into(); 8],
            intel_no_turbo: Some("1\n".into()),
            cpufreq_boost: None,
            proc_loadavg: Some("0.42 0.35 0.28 1/312 12345\n".into()),
            proc_meminfo: Some(
                "MemTotal:       16384000 kB\nMemFree:         4000000 kB\nMemAvailable:   12000000 kB\n"
                    .into(),
            ),
            proc_cpuinfo: Some("processor\t: 0\nflags\t\t: fpu vme avx2\n".into()),
            dmi_hint: Some("Lenovo ThinkPad".into()),
            ci_env: None,
            in_container: false,
        });

        assert!(rep.stable, "expected stable host, got {:?}", rep.warnings);
        assert!(rep.warnings.is_empty());
        assert_eq!(rep.findings.len(), 5);
        assert!(rep.findings.iter().all(|f| f.severity == AuditSeverity::Ok));
    }

    #[test]
    fn flags_powersave_mixed_governors_turbo_high_load_tight_ram_and_ci_vm() {
        let rep = evaluate_env_audit(&EnvAuditInputs {
            logical_cpus: 4,
            cpu_governors: vec![
                "performance".into(),
                "powersave".into(),
                "schedutil".into(),
                "powersave".into(),
            ],
            intel_no_turbo: Some("0\n".into()),
            cpufreq_boost: None,
            proc_loadavg: Some("3.50 2.10 1.40 4/200 99\n".into()),
            proc_meminfo: Some("MemTotal:        8000000 kB\nMemAvailable:     400000 kB\n".into()),
            proc_cpuinfo: Some("flags : fpu sse hypervisor avx\n".into()),
            dmi_hint: Some("QEMU Standard PC".into()),
            ci_env: Some("GITHUB_ACTIONS".into()),
            in_container: true,
        });

        assert!(!rep.stable);
        assert_eq!(rep.warnings.len(), 5);
        assert!(rep
            .warnings
            .iter()
            .any(|w| w.contains("mixed CPU scaling governors")));
        assert!(rep
            .warnings
            .iter()
            .any(|w| w.contains("Intel Turbo Boost is enabled")));
        assert!(rep
            .warnings
            .iter()
            .any(|w| w.contains("high host load average")));
        assert!(rep
            .warnings
            .iter()
            .any(|w| w.contains("tight available memory headroom")));
        assert!(rep.warnings.iter().any(|w| w.contains("CI=GITHUB_ACTIONS")
            && w.contains("container")
            && w.contains("hypervisor")
            && w.contains("QEMU")));
    }

    #[test]
    fn handles_single_non_performance_governor_and_cpufreq_boost() {
        let rep = evaluate_env_audit(&EnvAuditInputs {
            logical_cpus: 2,
            cpu_governors: vec!["schedutil".into(), "schedutil".into()],
            intel_no_turbo: None,
            cpufreq_boost: Some("1\n".into()),
            proc_loadavg: Some("0.50 0.40 0.30 1/50 10\n".into()),
            proc_meminfo: Some("MemTotal:        4000000 kB\nMemFree:          300000 kB\n".into()),
            proc_cpuinfo: Some("flags : fpu nonhypervisor_flag\n".into()),
            dmi_hint: None,
            ci_env: None,
            in_container: false,
        });

        assert!(!rep.stable);
        assert_eq!(rep.warnings.len(), 3);
        assert!(rep
            .warnings
            .iter()
            .any(|w| w.contains("CPU scaling governor is 'schedutil'")));
        assert!(rep
            .warnings
            .iter()
            .any(|w| w.contains("CPU frequency boost is enabled")));
        assert!(rep
            .warnings
            .iter()
            .any(|w| w.contains("tight available memory headroom")));
        // Ensure non-exact substring "nonhypervisor_flag" did not trigger hypervisor detection.
        assert!(!rep.warnings.iter().any(|w| w.contains("hypervisor")));
    }

    #[test]
    fn handles_malformed_proc_inputs_without_panicking() {
        let rep = evaluate_env_audit(&EnvAuditInputs {
            logical_cpus: 0,
            cpu_governors: vec!["   ".into()],
            intel_no_turbo: Some("invalid".into()),
            cpufreq_boost: Some("0".into()),
            proc_loadavg: Some("NaN 1.0 2.0".into()),
            proc_meminfo: Some("MemTotal: 0 kB\nMemAvailable: garbage\n".into()),
            proc_cpuinfo: Some("no colon line\nflags:\n".into()),
            dmi_hint: Some("".into()),
            ci_env: Some("".into()),
            in_container: false,
        });

        assert!(rep.stable);
        assert!(rep.warnings.is_empty());
        assert!(rep
            .findings
            .iter()
            .any(|f| f.check == "turbo_boost" && f.severity == AuditSeverity::Ok));
    }

    #[test]
    fn collects_probes_from_filesystem_fixture() {
        let seq = AUDIT_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let root =
            std::env::temp_dir().join(format!("oa_env_audit_{}_{}", std::process::id(), seq));
        let _ = fs::remove_dir_all(&root);

        let sys_cpu = root.join("sys").join("devices").join("system").join("cpu");
        fs::create_dir_all(sys_cpu.join("cpu0").join("cpufreq")).unwrap();
        fs::create_dir_all(sys_cpu.join("cpu1").join("cpufreq")).unwrap();
        fs::create_dir_all(sys_cpu.join("cpufreq")).unwrap();
        fs::create_dir_all(sys_cpu.join("intel_pstate")).unwrap();
        fs::create_dir_all(root.join("sys").join("class").join("dmi").join("id")).unwrap();
        fs::create_dir_all(root.join("proc")).unwrap();

        fs::write(
            sys_cpu
                .join("cpu0")
                .join("cpufreq")
                .join("scaling_governor"),
            "powersave\n",
        )
        .unwrap();
        fs::write(
            sys_cpu
                .join("cpu1")
                .join("cpufreq")
                .join("scaling_governor"),
            "powersave\n",
        )
        .unwrap();
        fs::write(sys_cpu.join("intel_pstate").join("no_turbo"), "0\n").unwrap();
        fs::write(root.join("proc").join("loadavg"), "0.20 0.15 0.10 1/80 5\n").unwrap();
        fs::write(
            root.join("proc").join("meminfo"),
            "MemTotal: 8388608 kB\nMemAvailable: 6291456 kB\n",
        )
        .unwrap();
        fs::write(
            root.join("proc").join("cpuinfo"),
            "processor : 0\nflags : fpu sse\n",
        )
        .unwrap();
        fs::write(
            root.join("sys")
                .join("class")
                .join("dmi")
                .join("id")
                .join("sys_vendor"),
            "Amazon EC2\n",
        )
        .unwrap();

        let rep =
            collect_env_audit_from_paths(&root.join("sys"), &root.join("proc"), 2, None, false);
        let _ = fs::remove_dir_all(&root);

        assert!(!rep.stable);
        assert_eq!(rep.warnings.len(), 3);
        assert!(rep.warnings.iter().any(|w| w.contains("powersave")));
        assert!(rep.warnings.iter().any(|w| w.contains("Intel Turbo Boost")));
        assert!(rep.warnings.iter().any(|w| w.contains("AWS EC2")));
    }
}
