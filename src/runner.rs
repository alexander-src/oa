use std::cell::Cell;
use std::ffi::OsStr;
use std::fs;
use std::io::Read;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
#[cfg(target_os = "linux")]
use std::sync::OnceLock;
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

thread_local! {
    /// Thread-local default per-command timeout in microseconds (`0` disables timeout).
    static DEFAULT_TIMEOUT_US: Cell<u64> = const { Cell::new(0) };
}

/// Maximum allowed per-run timeout (24 hours).
pub const MAX_TIMEOUT_SECS: f64 = 86_400.0;

/// Parses a human-friendly per-run timeout specification (`5`, `0.5`, `2.5s`, `500ms`) into seconds.
pub fn parse_timeout_secs(raw: &str) -> Result<f64, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(
            "--timeout requires a positive duration in seconds (e.g. 5, 0.5, 500ms)".into(),
        );
    }
    let lower = trimmed.to_ascii_lowercase();
    let secs =
        if let Some(num_str) = lower.strip_suffix("ms") {
            let ms: f64 = num_str.trim().parse().map_err(|_| {
                format!("invalid --timeout '{raw}' (expected positive seconds or ms)")
            })?;
            ms / 1000.0
        } else if let Some(num_str) = lower.strip_suffix('s') {
            num_str.trim().parse::<f64>().map_err(|_| {
                format!("invalid --timeout '{raw}' (expected positive seconds or ms)")
            })?
        } else {
            lower.parse::<f64>().map_err(|_| {
                format!("invalid --timeout '{raw}' (expected positive seconds or ms)")
            })?
        };
    validate_timeout_secs(secs).map_err(|e| format!("invalid --timeout '{raw}': {e}"))
}

fn normalize_hook_cmd(flag: &str, raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(format!("{flag} requires a non-empty shell command"));
    }
    Ok(trimmed.to_string())
}

/// Validates and trims a per-run `--prepare` command string.
pub fn normalize_prepare_cmd(raw: &str) -> Result<String, String> {
    normalize_hook_cmd("--prepare", raw)
}

/// Validates and trims a per-run `--cleanup` command string.
pub fn normalize_cleanup_cmd(raw: &str) -> Result<String, String> {
    normalize_hook_cmd("--cleanup", raw)
}

fn run_hook_cmd(
    label: &str,
    hook_cmd: Option<&str>,
    cwd: &Path,
    env_vars: &[(String, String)],
) -> Result<(), String> {
    let Some(raw) = hook_cmd else {
        return Ok(());
    };
    let cmd = raw.trim();
    if cmd.is_empty() {
        return Ok(());
    }
    let out = run_command_with_env(cmd, cwd, None, false, env_vars)?;
    if out.exit_code != 0 {
        let detail = if !out.stderr.is_empty() {
            String::from_utf8_lossy(&out.stderr)
                .trim()
                .chars()
                .take(300)
                .collect::<String>()
        } else {
            String::from_utf8_lossy(&out.stdout)
                .trim()
                .chars()
                .take(300)
                .collect::<String>()
        };
        return if detail.is_empty() {
            Err(format!(
                "{label} command failed (exit {}): {cmd}",
                out.exit_code
            ))
        } else {
            Err(format!(
                "{label} command failed (exit {}): {detail}",
                out.exit_code
            ))
        };
    }
    Ok(())
}

/// Executes an optional per-run prepare hook before a benchmark invocation.
///
/// The hook inherits the target working directory, `--env` variables, and any active
/// `ScopedCommandTimeout`, and is excluded from the timed wall-clock and peak-RSS sample.
pub fn run_prepare_cmd(
    prepare_cmd: Option<&str>,
    cwd: &Path,
    env_vars: &[(String, String)],
) -> Result<(), String> {
    run_hook_cmd("prepare", prepare_cmd, cwd, env_vars)
}

/// Executes an optional per-run cleanup hook after a benchmark invocation.
///
/// The hook inherits the target working directory, `--env` variables, and any active
/// `ScopedCommandTimeout`, and is excluded from the timed wall-clock and peak-RSS sample.
pub fn run_cleanup_cmd(
    cleanup_cmd: Option<&str>,
    cwd: &Path,
    env_vars: &[(String, String)],
) -> Result<(), String> {
    run_hook_cmd("cleanup", cleanup_cmd, cwd, env_vars)
}

/// Runs `cmd` wrapped with optional untimed `prepare_cmd` (before) and `cleanup_cmd` (after).
///
/// If `cmd` errors (for example, spawn failure or timeout) or exits non-zero, `cleanup_cmd`
/// is still attempted best-effort while preserving `cmd`'s error or non-zero exit status.
/// When `cmd` exits 0, any `cleanup_cmd` failure is returned as `Err`.
pub fn run_command_with_hooks(
    cmd: &str,
    cwd: &Path,
    pin_core: Option<usize>,
    measure_rusage: bool,
    env_vars: &[(String, String)],
    prepare_cmd: Option<&str>,
    cleanup_cmd: Option<&str>,
) -> Result<RunOutcome, String> {
    run_prepare_cmd(prepare_cmd, cwd, env_vars)?;
    let res = run_command_with_env(cmd, cwd, pin_core, measure_rusage, env_vars);
    let cleanup_res = run_cleanup_cmd(cleanup_cmd, cwd, env_vars);
    let out = res?;
    if out.exit_code == 0 {
        cleanup_res?;
    }
    Ok(out)
}

/// Validates a numeric timeout in seconds (`> 0.0`, finite, `<= MAX_TIMEOUT_SECS`).
pub fn validate_timeout_secs(secs: f64) -> Result<f64, String> {
    if !secs.is_finite() || secs <= 0.0 {
        return Err(format!(
            "invalid timeout {secs}: expected a finite value > 0 seconds"
        ));
    }
    if secs > MAX_TIMEOUT_SECS {
        return Err(format!(
            "invalid timeout {secs}s: exceeds maximum allowed timeout ({MAX_TIMEOUT_SECS}s)"
        ));
    }
    Ok(secs)
}

fn duration_to_micros_nonzero(timeout: Option<Duration>) -> u64 {
    match timeout {
        None => 0,
        Some(d) => {
            let us = d.as_micros();
            if us == 0 {
                1
            } else if us > u64::MAX as u128 {
                u64::MAX
            } else {
                us as u64
            }
        }
    }
}

/// Returns the active default per-command timeout for the current thread, if any.
pub fn default_command_timeout() -> Option<Duration> {
    let us = DEFAULT_TIMEOUT_US.with(Cell::get);
    if us == 0 {
        None
    } else {
        Some(Duration::from_micros(us))
    }
}

/// RAII guard that scopes a thread-local per-command timeout and restores the previous value on drop.
pub struct ScopedCommandTimeout {
    prev_us: u64,
}

impl ScopedCommandTimeout {
    pub fn from_secs(timeout_secs: Option<f64>) -> Self {
        let dur = timeout_secs
            .filter(|v| v.is_finite() && *v > 0.0)
            .map(Duration::from_secs_f64);
        Self::new(dur)
    }

    pub fn new(timeout: Option<Duration>) -> Self {
        let next_us = duration_to_micros_nonzero(timeout);
        let prev_us = DEFAULT_TIMEOUT_US.with(|slot| slot.replace(next_us));
        Self { prev_us }
    }
}

impl Drop for ScopedCommandTimeout {
    fn drop(&mut self) {
        DEFAULT_TIMEOUT_US.with(|slot| slot.set(self.prev_us));
    }
}

/// Result of executing a shell command in a target working directory.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunOutcome {
    pub exit_code: i32,
    pub wall_ms: f64,
    pub user_ms: Option<f64>,
    pub sys_ms: Option<f64>,
    pub peak_rss_kb: Option<u64>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

/// Host hardware and OS metadata recorded in benchmark reports.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HostInfo {
    pub os: String,
    pub arch: String,
    pub cpu_model: String,
    pub logical_cpus: usize,
}

pub fn collect_host_info() -> HostInfo {
    let os = std::env::consts::OS.to_string();
    let arch = std::env::consts::ARCH.to_string();
    let logical_cpus = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1);

    let cpu_model = detect_cpu_model().unwrap_or_else(|| format!("{arch} ({logical_cpus} CPUs)"));

    HostInfo {
        os,
        arch,
        cpu_model,
        logical_cpus,
    }
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn parse_linux_cpuinfo(content: &str) -> Option<String> {
    let mut model_fallback: Option<String> = None;
    let mut hardware_fallback: Option<String> = None;
    for line in content.lines() {
        let Some((raw_key, raw_val)) = line.split_once(':') else {
            continue;
        };
        let key = raw_key.trim();
        let val = raw_val.trim();
        if val.is_empty() {
            continue;
        }
        if key == "model name" {
            return Some(val.to_string());
        }
        if key == "Model" && model_fallback.is_none() {
            model_fallback = Some(val.to_string());
        } else if key == "Hardware" && hardware_fallback.is_none() {
            hardware_fallback = Some(val.to_string());
        }
    }
    model_fallback.or(hardware_fallback)
}

fn detect_cpu_model() -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        if let Ok(content) = fs::read_to_string("/proc/cpuinfo") {
            if let Some(model) = parse_linux_cpuinfo(&content) {
                return Some(model);
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Ok(out) = Command::new("sysctl")
            .args(["-n", "machdep.cpu.brand_string"])
            .output()
        {
            if out.status.success() {
                let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
                if !s.is_empty() {
                    return Some(s);
                }
            }
        }
    }
    #[cfg(target_os = "windows")]
    {
        if let Ok(val) = std::env::var("PROCESSOR_IDENTIFIER") {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

pub fn shell_command(cmd: &str, cwd: &Path) -> Command {
    #[cfg(target_os = "windows")]
    let mut c = {
        use std::os::windows::process::CommandExt;
        let mut c = Command::new("cmd");
        c.raw_arg("/S /C").raw_arg(format!("\"{cmd}\""));
        c
    };
    #[cfg(not(target_os = "windows"))]
    let mut c = {
        let mut c = Command::new("sh");
        c.args(["-c", cmd]);
        c
    };
    c.current_dir(cwd);
    c
}

#[cfg(unix)]
fn is_executable_file(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    match fs::metadata(path) {
        Ok(meta) => meta.is_file() && (meta.permissions().mode() & 0o111 != 0),
        Err(_) => false,
    }
}

#[cfg(not(unix))]
fn is_executable_file(path: &Path) -> bool {
    fs::metadata(path).map(|m| m.is_file()).unwrap_or(false)
}

fn is_executable_candidate(path: &Path, pathext: Option<&OsStr>) -> bool {
    #[cfg(windows)]
    {
        if path.extension().is_some() && is_executable_file(path) {
            return true;
        }
        let exts = pathext
            .and_then(|s| s.to_str())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(".COM;.EXE;.BAT;.CMD");
        for raw_ext in exts.split(';') {
            let ext = raw_ext.trim();
            if ext.is_empty() {
                continue;
            }
            let mut candidate = path.as_os_str().to_os_string();
            if !ext.starts_with('.') {
                candidate.push(".");
            }
            candidate.push(ext);
            if is_executable_file(Path::new(&candidate)) {
                return true;
            }
        }
        false
    }
    #[cfg(not(windows))]
    {
        let _ = pathext;
        is_executable_file(path)
    }
}

fn command_exists_in_path(bin: &str, path_var: Option<&OsStr>, pathext: Option<&OsStr>) -> bool {
    let trimmed = bin.trim();
    if trimmed.is_empty() || trimmed != bin || bin.contains('\0') {
        return false;
    }
    let has_path_sep = bin.contains('/')
        || (cfg!(windows) && bin.contains('\\'))
        || Path::new(bin).components().count() > 1;
    if has_path_sep {
        return is_executable_candidate(Path::new(bin), pathext);
    }
    let Some(paths) = path_var else {
        return false;
    };
    for dir in std::env::split_paths(paths) {
        if dir.as_os_str().is_empty() {
            continue;
        }
        if is_executable_candidate(&dir.join(bin), pathext) {
            return true;
        }
    }
    false
}

/// Checks whether `bin` resolves to an executable on `PATH` (or as an explicit path) without spawning a shell.
pub fn command_exists(bin: &str) -> bool {
    let path_var = std::env::var_os("PATH");
    let pathext = std::env::var_os("PATHEXT");
    command_exists_in_path(bin, path_var.as_deref(), pathext.as_deref())
}

/// Returns true on Linux when `/usr/bin/time` exists and identifies as GNU time
/// (avoiding BusyBox `/usr/bin/time`, which rejects `-f`/`-o`).
pub fn has_gnu_time() -> bool {
    #[cfg(target_os = "linux")]
    {
        static HAS_GNU_TIME: OnceLock<bool> = OnceLock::new();
        *HAS_GNU_TIME.get_or_init(|| {
            if !Path::new("/usr/bin/time").is_file() {
                return false;
            }
            match Command::new("/usr/bin/time").arg("--version").output() {
                Ok(out) if out.status.success() => {
                    let stdout = String::from_utf8_lossy(&out.stdout);
                    let stderr = String::from_utf8_lossy(&out.stderr);
                    stdout.contains("GNU") || stderr.contains("GNU")
                }
                _ => false,
            }
        })
    }
    #[cfg(not(target_os = "linux"))]
    {
        false
    }
}

/// Parses `OA_RUSAGE <user_s> <sys_s> <peak_rss_kb>` lines into `(user_ms, sys_ms, peak_rss_kb)`.
fn parse_oa_rusage(content: &str) -> (Option<f64>, Option<f64>, Option<u64>) {
    let mut user_ms = None;
    let mut sys_ms = None;
    let mut peak_rss_kb = None;
    for line in content.lines() {
        if let Some(rest) = line.strip_prefix("OA_RUSAGE ") {
            let parts: Vec<&str> = rest.split_whitespace().collect();
            if parts.len() == 3 {
                user_ms = parts[0]
                    .parse::<f64>()
                    .ok()
                    .filter(|v| v.is_finite() && *v >= 0.0)
                    .map(|s| s * 1000.0);
                sys_ms = parts[1]
                    .parse::<f64>()
                    .ok()
                    .filter(|v| v.is_finite() && *v >= 0.0)
                    .map(|s| s * 1000.0);
                peak_rss_kb = parts[2].parse::<u64>().ok();
            }
        }
    }
    (user_ms, sys_ms, peak_rss_kb)
}

fn parse_bsd_rusage_counter_line(line: &str) -> Option<(u64, &str)> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut parts = trimmed.splitn(2, char::is_whitespace);
    let num_str = parts.next()?;
    let label = parts.next()?.trim();
    let val = num_str.parse::<u64>().ok()?;
    let is_known = matches!(
        label,
        "maximum resident set size"
            | "average shared memory size"
            | "average unshared data size"
            | "average unshared stack size"
            | "page reclaims"
            | "page faults"
            | "swaps"
            | "block input operations"
            | "block output operations"
            | "messages sent"
            | "messages received"
            | "signals received"
            | "voluntary context switches"
            | "involuntary context switches"
            | "instructions retired"
            | "cycles elapsed"
            | "peak memory footprint"
    );
    if is_known {
        Some((val, label))
    } else {
        None
    }
}

fn parse_bsd_time_header_line(line: &str) -> Option<(usize, f64, f64)> {
    let stripped = line.trim_end_matches(['\r', '\n']);
    let mut tokens: Vec<(usize, &str)> = Vec::new();
    let mut in_tok = false;
    let mut tok_start = 0usize;
    for (idx, ch) in stripped.char_indices() {
        if ch.is_whitespace() {
            if in_tok {
                tokens.push((tok_start, &stripped[tok_start..idx]));
                in_tok = false;
            }
        } else if !in_tok {
            tok_start = idx;
            in_tok = true;
        }
    }
    if in_tok {
        tokens.push((tok_start, &stripped[tok_start..]));
    }
    if tokens.len() < 6 {
        return None;
    }
    let tail = &tokens[tokens.len() - 6..];
    if tail[1].1 != "real" || tail[3].1 != "user" || tail[5].1 != "sys" {
        return None;
    }
    let real_s = tail[0].1.parse::<f64>().ok()?;
    let user_s = tail[2].1.parse::<f64>().ok()?;
    let sys_s = tail[4].1.parse::<f64>().ok()?;
    if !real_s.is_finite()
        || !user_s.is_finite()
        || !sys_s.is_finite()
        || real_s < 0.0
        || user_s < 0.0
        || sys_s < 0.0
    {
        return None;
    }
    let prefix_end = if tokens.len() == 6 {
        0
    } else {
        stripped[..tail[0].0].trim_end().len()
    };
    Some((prefix_end, user_s * 1000.0, sys_s * 1000.0))
}

/// Parses and strips a trailing macOS/BSD `/usr/bin/time -l` block from stderr,
/// returning `(user_ms, sys_ms, peak_rss_kb, cleaned_stderr)`.
fn parse_and_strip_bsd_time_stderr(
    stderr: &str,
) -> (Option<f64>, Option<f64>, Option<u64>, String) {
    if stderr.is_empty() {
        return (None, None, None, String::new());
    }
    let lines: Vec<&str> = stderr.split_inclusive('\n').collect();
    let mut end = lines.len();
    while end > 0 && lines[end - 1].trim().is_empty() {
        end -= 1;
    }
    if end == 0 {
        return (None, None, None, stderr.to_string());
    }

    let mut block_start = end;
    let mut peak_rss_kb = None;
    while block_start > 0 {
        let line = lines[block_start - 1];
        if let Some((val, label)) = parse_bsd_rusage_counter_line(line) {
            if label == "maximum resident set size" {
                peak_rss_kb = Some(val / 1024);
            }
            block_start -= 1;
        } else {
            break;
        }
    }

    let counter_lines = end - block_start;
    if counter_lines == 0 {
        return (None, None, None, stderr.to_string());
    }

    if block_start > 0 {
        if let Some((prefix_end, user_ms, sys_ms)) =
            parse_bsd_time_header_line(lines[block_start - 1])
        {
            let header_idx = block_start - 1;
            let mut cleaned = String::new();
            for l in &lines[..header_idx] {
                cleaned.push_str(l);
            }
            if prefix_end > 0 {
                cleaned.push_str(&lines[header_idx][..prefix_end]);
            }
            return (Some(user_ms), Some(sys_ms), peak_rss_kb, cleaned);
        }
    }

    if peak_rss_kb.is_some() {
        let mut cleaned = String::new();
        for l in &lines[..block_start] {
            cleaned.push_str(l);
        }
        return (None, None, peak_rss_kb, cleaned);
    }

    (None, None, None, stderr.to_string())
}

#[cfg(unix)]
const PY_RUSAGE_WRAPPER: &str = "import resource,subprocess,sys; tf,cmd=sys.argv[1],sys.argv[2]; p=subprocess.run(['sh','-c',cmd]); r=resource.getrusage(resource.RUSAGE_CHILDREN); rss=r.ru_maxrss//1024 if sys.platform=='darwin' else r.ru_maxrss; open(tf,'w').write(f'OA_RUSAGE {r.ru_utime:.6f} {r.ru_stime:.6f} {rss}\\n'); sys.exit(p.returncode)";

#[cfg(windows)]
const WIN_RUSAGE_WRAPPER: &str = r#"import ctypes,ctypes.wintypes as wt,subprocess,sys
class PMC(ctypes.Structure):
    _fields_=[('cb',wt.DWORD),('PageFaultCount',wt.DWORD),('PeakWorkingSetSize',ctypes.c_size_t),('WorkingSetSize',ctypes.c_size_t),('QuotaPeakPagedPoolUsage',ctypes.c_size_t),('QuotaPagedPoolUsage',ctypes.c_size_t),('QuotaPeakNonPagedPoolUsage',ctypes.c_size_t),('QuotaNonPagedPoolUsage',ctypes.c_size_t),('PagefileUsage',ctypes.c_size_t),('PeakPagefileUsage',ctypes.c_size_t)]
class JBASIC(ctypes.Structure):
    _fields_=[('PerProcessUserTimeLimit',ctypes.c_int64),('PerJobUserTimeLimit',ctypes.c_int64),('LimitFlags',wt.DWORD),('MinimumWorkingSetSize',ctypes.c_size_t),('MaximumWorkingSetSize',ctypes.c_size_t),('ActiveProcessLimit',wt.DWORD),('Affinity',ctypes.c_size_t),('PriorityClass',wt.DWORD),('SchedulingClass',wt.DWORD)]
class IOC(ctypes.Structure):
    _fields_=[(n,ctypes.c_uint64) for n in ('a','b','c','d','e','f')]
class JEXT(ctypes.Structure):
    _fields_=[('BasicLimitInformation',JBASIC),('IoInfo',IOC),('ProcessMemoryLimit',ctypes.c_size_t),('JobMemoryLimit',ctypes.c_size_t),('PeakProcessMemoryUsed',ctypes.c_size_t),('PeakJobMemoryUsed',ctypes.c_size_t)]
class JACC(ctypes.Structure):
    _fields_=[('TotalUserTime',ctypes.c_int64),('TotalKernelTime',ctypes.c_int64),('ThisPeriodTotalUserTime',ctypes.c_int64),('ThisPeriodTotalKernelTime',ctypes.c_int64),('TotalPageFaultCount',wt.DWORD),('TotalProcesses',wt.DWORD),('ActiveProcesses',wt.DWORD),('TotalTerminatedProcesses',wt.DWORD)]
k32=ctypes.WinDLL('kernel32',use_last_error=True)
k32.K32GetProcessMemoryInfo.argtypes=[wt.HANDLE,ctypes.POINTER(PMC),wt.DWORD]
k32.K32GetProcessMemoryInfo.restype=wt.BOOL
k32.GetProcessTimes.argtypes=[wt.HANDLE,ctypes.POINTER(wt.FILETIME),ctypes.POINTER(wt.FILETIME),ctypes.POINTER(wt.FILETIME),ctypes.POINTER(wt.FILETIME)]
k32.GetProcessTimes.restype=wt.BOOL
k32.CreateJobObjectW.argtypes=[ctypes.c_void_p,wt.LPCWSTR]
k32.CreateJobObjectW.restype=wt.HANDLE
k32.AssignProcessToJobObject.argtypes=[wt.HANDLE,wt.HANDLE]
k32.AssignProcessToJobObject.restype=wt.BOOL
k32.QueryInformationJobObject.argtypes=[wt.HANDLE,ctypes.c_int,ctypes.c_void_p,wt.DWORD,ctypes.POINTER(wt.DWORD)]
k32.QueryInformationJobObject.restype=wt.BOOL
k32.CloseHandle.argtypes=[wt.HANDLE]
tf,cmd=sys.argv[1],sys.argv[2]
use_shell=any(ch in cmd for ch in '|&><^%;')
p=None
if not use_shell:
    try:
        p=subprocess.Popen(cmd,shell=False)
    except OSError:
        p=None
if p is None:
    p=subprocess.Popen(cmd,shell=True)
job=k32.CreateJobObjectW(None,None)
if job:
    k32.AssignProcessToJobObject(job,int(p._handle))
rc=p.wait()
pmc=PMC()
pmc.cb=ctypes.sizeof(PMC)
peak_bytes=pmc.PeakWorkingSetSize if k32.K32GetProcessMemoryInfo(int(p._handle),ctypes.byref(pmc),pmc.cb) else 0
user_s,sys_s=0.0,0.0
job_cpu_ok=False
if job:
    jext=JEXT()
    ret_len=wt.DWORD(0)
    if k32.QueryInformationJobObject(job,9,ctypes.byref(jext),ctypes.sizeof(JEXT),ctypes.byref(ret_len)):
        peak_bytes=max(peak_bytes,int(jext.PeakJobMemoryUsed))
    jacc=JACC()
    ret_len2=wt.DWORD(0)
    if k32.QueryInformationJobObject(job,1,ctypes.byref(jacc),ctypes.sizeof(JACC),ctypes.byref(ret_len2)):
        user_s=max(0,int(jacc.TotalUserTime))/1e7
        sys_s=max(0,int(jacc.TotalKernelTime))/1e7
        job_cpu_ok=True
    k32.CloseHandle(job)
c_t,e_t,k_t,u_t=wt.FILETIME(),wt.FILETIME(),wt.FILETIME(),wt.FILETIME()
if k32.GetProcessTimes(int(p._handle),ctypes.byref(c_t),ctypes.byref(e_t),ctypes.byref(k_t),ctypes.byref(u_t)):
    p_user=((u_t.dwHighDateTime<<32)|u_t.dwLowDateTime)/1e7
    p_sys=((k_t.dwHighDateTime<<32)|k_t.dwLowDateTime)/1e7
    if job_cpu_ok:
        user_s=max(user_s,p_user)
        sys_s=max(sys_s,p_sys)
    else:
        user_s,sys_s=p_user,p_sys
rss_kb=max(1,int(peak_bytes)//1024) if peak_bytes>0 else 0
if rss_kb>0:
    open(tf,'w').write(f'OA_RUSAGE {user_s:.6f} {sys_s:.6f} {rss_kb}\n')
sys.exit(rc)
"#;

#[cfg(windows)]
fn windows_python_bin() -> Option<&'static str> {
    if command_exists("python") {
        Some("python")
    } else if command_exists("python3") {
        Some("python3")
    } else {
        None
    }
}

/// Runs a command with optional CPU core pinning (`taskset` on Linux) and optional resource stats (`/usr/bin/time`, Python `resource`, or Windows Win32 `K32GetProcessMemoryInfo` / JobObject).
pub fn run_command(
    cmd: &str,
    cwd: &Path,
    pin_core: Option<usize>,
    measure_rusage: bool,
) -> Result<RunOutcome, String> {
    run_command_with_env(cmd, cwd, pin_core, measure_rusage, &[])
}

/// Runs a command with extra environment variables applied cleanly across platforms.
pub fn run_command_with_env(
    cmd: &str,
    cwd: &Path,
    pin_core: Option<usize>,
    measure_rusage: bool,
    env_vars: &[(String, String)],
) -> Result<RunOutcome, String> {
    run_command_with_timeout(
        cmd,
        cwd,
        pin_core,
        measure_rusage,
        env_vars,
        default_command_timeout(),
    )
}

fn kill_child_tree_best_effort(pid: u32) {
    #[cfg(unix)]
    {
        if command_exists("pkill") {
            let _ = Command::new("pkill")
                .args(["-KILL", "-P", &pid.to_string()])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }
    #[cfg(windows)]
    {
        let _ = Command::new("taskkill")
            .args(["/F", "/T", "/PID", &pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

fn execute_command_with_timeout(
    command: &mut Command,
    cmd: &str,
    cwd: &Path,
    timeout: Option<Duration>,
) -> Result<(Output, f64), String> {
    let start = Instant::now();
    let Some(limit) = timeout else {
        let output = command
            .output()
            .map_err(|e| format!("failed to execute '{cmd}' in '{}': {e}", cwd.display()))?;
        return Ok((output, start.elapsed().as_secs_f64() * 1000.0));
    };

    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = command
        .spawn()
        .map_err(|e| format!("failed to execute '{cmd}' in '{}': {e}", cwd.display()))?;
    let pid = child.id();

    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let stdout_thread = thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut pipe) = stdout_pipe {
            let _ = pipe.read_to_end(&mut buf);
        }
        buf
    });
    let stderr_thread = thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut pipe) = stderr_pipe {
            let _ = pipe.read_to_end(&mut buf);
        }
        buf
    });

    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                let elapsed = start.elapsed();
                if elapsed >= limit {
                    kill_child_tree_best_effort(pid);
                    let _ = child.kill();
                    let _ = child.wait();
                    drop(stdout_thread);
                    drop(stderr_thread);
                    return Err(format!(
                        "command '{cmd}' timed out after {:.3}s (limit {:.3}s)",
                        elapsed.as_secs_f64(),
                        limit.as_secs_f64()
                    ));
                }
                let remaining = limit.saturating_sub(elapsed);
                let step = if elapsed < Duration::from_millis(50) {
                    Duration::from_millis(1)
                } else if elapsed < Duration::from_millis(500) {
                    Duration::from_millis(5)
                } else {
                    Duration::from_millis(15)
                };
                thread::sleep(step.min(remaining));
            }
            Err(e) => {
                kill_child_tree_best_effort(pid);
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!(
                    "failed waiting on '{cmd}' in '{}': {e}",
                    cwd.display()
                ));
            }
        }
    };

    let wall_ms = start.elapsed().as_secs_f64() * 1000.0;
    let stdout = stdout_thread.join().unwrap_or_default();
    let stderr = stderr_thread.join().unwrap_or_default();
    Ok((
        Output {
            status,
            stdout,
            stderr,
        },
        wall_ms,
    ))
}

/// Runs a command with extra environment variables and an optional per-run wall-clock timeout.
pub fn run_command_with_timeout(
    cmd: &str,
    cwd: &Path,
    pin_core: Option<usize>,
    measure_rusage: bool,
    env_vars: &[(String, String)],
    timeout: Option<Duration>,
) -> Result<RunOutcome, String> {
    let mut user_ms = None;
    let mut sys_ms = None;
    let mut peak_rss_kb = None;

    let use_gnu_time = measure_rusage && has_gnu_time();

    #[cfg(target_os = "macos")]
    let use_bsd_time = measure_rusage && Path::new("/usr/bin/time").is_file();
    #[cfg(not(target_os = "macos"))]
    let use_bsd_time = false;

    #[cfg(unix)]
    let use_py_rusage =
        measure_rusage && !use_gnu_time && !use_bsd_time && command_exists("python3");
    #[cfg(not(unix))]
    let use_py_rusage = false;

    #[cfg(windows)]
    let win_py_bin = if measure_rusage {
        windows_python_bin()
    } else {
        None
    };
    #[cfg(not(windows))]
    let win_py_bin: Option<&'static str> = None;

    let time_file = if use_gnu_time || use_py_rusage || win_py_bin.is_some() {
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let p = std::env::temp_dir().join(format!("oa_rusage_{}_{}.txt", std::process::id(), seq));
        Some(p)
    } else {
        None
    };

    let mut command = if use_gnu_time {
        let tf = time_file.as_ref().expect("time_file set");
        let mut c = if let Some(core) = pin_core {
            if command_exists("taskset") {
                let mut tc = Command::new("taskset");
                tc.args(["-c", &core.to_string(), "/usr/bin/time"]);
                tc
            } else {
                Command::new("/usr/bin/time")
            }
        } else {
            Command::new("/usr/bin/time")
        };
        c.args([
            "-f",
            "OA_RUSAGE %U %S %M",
            "-o",
            &tf.to_string_lossy(),
            "sh",
            "-c",
            cmd,
        ]);
        c.current_dir(cwd);
        c
    } else if use_py_rusage {
        #[cfg(unix)]
        let mut c = {
            let tf = time_file.as_ref().expect("time_file set");
            #[cfg(target_os = "linux")]
            let mut inner = if let Some(core) = pin_core {
                if command_exists("taskset") {
                    let mut tc = Command::new("taskset");
                    tc.args(["-c", &core.to_string(), "python3"]);
                    tc
                } else {
                    Command::new("python3")
                }
            } else {
                Command::new("python3")
            };
            #[cfg(not(target_os = "linux"))]
            let mut inner = {
                let _ = pin_core;
                Command::new("python3")
            };
            inner.args(["-c", PY_RUSAGE_WRAPPER, &tf.to_string_lossy(), cmd]);
            inner.current_dir(cwd);
            inner
        };
        #[cfg(not(unix))]
        let mut c = shell_command(cmd, cwd);
        c.current_dir(cwd);
        c
    } else if let Some(py_bin) = win_py_bin {
        #[cfg(windows)]
        let mut c = {
            let _ = pin_core;
            let tf = time_file.as_ref().expect("time_file set");
            let mut inner = Command::new(py_bin);
            inner.args(["-c", WIN_RUSAGE_WRAPPER, &tf.to_string_lossy(), cmd]);
            inner.current_dir(cwd);
            inner
        };
        #[cfg(not(windows))]
        let mut c = {
            let _ = py_bin;
            shell_command(cmd, cwd)
        };
        c.current_dir(cwd);
        c
    } else if use_bsd_time {
        let mut c = Command::new("/usr/bin/time");
        c.args(["-l", "sh", "-c", cmd]);
        c.current_dir(cwd);
        c
    } else {
        #[cfg(target_os = "linux")]
        let mut c = if let Some(core) = pin_core {
            if command_exists("taskset") {
                let mut tc = Command::new("taskset");
                tc.args(["-c", &core.to_string(), "sh", "-c", cmd]);
                tc.current_dir(cwd);
                tc
            } else {
                shell_command(cmd, cwd)
            }
        } else {
            shell_command(cmd, cwd)
        };
        #[cfg(not(target_os = "linux"))]
        let mut c = {
            let _ = pin_core;
            shell_command(cmd, cwd)
        };
        c.current_dir(cwd);
        c
    };

    for (k, v) in env_vars {
        command.env(k, v);
    }

    let (output, wall_ms) = match execute_command_with_timeout(&mut command, cmd, cwd, timeout) {
        Ok(res) => res,
        Err(err) => {
            if let Some(tf) = time_file {
                let _ = fs::remove_file(tf);
            }
            return Err(err);
        }
    };

    let mut stderr = output.stderr;

    if let Some(tf) = time_file {
        if let Ok(content) = fs::read_to_string(&tf) {
            let (u, s, rss) = parse_oa_rusage(&content);
            user_ms = u;
            sys_ms = s;
            peak_rss_kb = rss;
        }
        let _ = fs::remove_file(tf);
    } else if use_bsd_time {
        let stderr_str = String::from_utf8_lossy(&stderr);
        let (u, s, rss, cleaned) = parse_and_strip_bsd_time_stderr(&stderr_str);
        user_ms = u;
        sys_ms = s;
        peak_rss_kb = rss;
        stderr = cleaned.into_bytes();
    }

    Ok(RunOutcome {
        exit_code: output.status.code().unwrap_or(-1),
        wall_ms,
        user_ms,
        sys_ms,
        peak_rss_kb,
        stdout: output.stdout,
        stderr,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;

    #[test]
    fn parse_and_strip_bsd_time_stderr_extracts_metrics_and_strips_rusage_block() {
        let raw = "\
warning: slow path triggered
        0.42 real         0.31 user         0.08 sys
          10485760  maximum resident set size
                 0  average shared memory size
                 0  average unshared data size
                 0  average unshared stack size
               512  page reclaims
                 0  page faults
                 0  swaps
                 0  block input operations
                 0  block output operations
                 0  messages sent
                 0  messages received
                 0  signals received
                14  voluntary context switches
                 2  involuntary context switches
        1234567890  instructions retired
         987654321  cycles elapsed
          12582912  peak memory footprint
";
        let (u, s, rss, cleaned) = parse_and_strip_bsd_time_stderr(raw);
        assert!((u.unwrap() - 310.0).abs() < 1e-6);
        assert!((s.unwrap() - 80.0).abs() < 1e-6);
        assert_eq!(rss, Some(10240));
        assert_eq!(cleaned, "warning: slow path triggered\n");

        // No child stderr -> cleaned stderr is completely empty.
        let bare = "\
        0.10 real         0.05 user         0.01 sys
           2097152  maximum resident set size
               100  page reclaims
";
        let (u2, s2, rss2, cleaned2) = parse_and_strip_bsd_time_stderr(bare);
        assert!((u2.unwrap() - 50.0).abs() < 1e-6);
        assert!((s2.unwrap() - 10.0).abs() < 1e-6);
        assert_eq!(rss2, Some(2048));
        assert_eq!(cleaned2, "");

        // Child stderr without trailing newline before BSD time header.
        let no_nl = "partial err        0.15 real         0.10 user         0.02 sys\n   4194304  maximum resident set size\n";
        let (u3, s3, rss3, cleaned3) = parse_and_strip_bsd_time_stderr(no_nl);
        assert!((u3.unwrap() - 100.0).abs() < 1e-6);
        assert!((s3.unwrap() - 20.0).abs() < 1e-6);
        assert_eq!(rss3, Some(4096));
        assert_eq!(cleaned3, "partial err");

        // Unrelated stderr must not be altered.
        let unrelated = "error: 1.0 real 0.5 user 0.2 sys\nstill child output\n";
        let (u4, s4, rss4, cleaned4) = parse_and_strip_bsd_time_stderr(unrelated);
        assert!(u4.is_none());
        assert!(s4.is_none());
        assert!(rss4.is_none());
        assert_eq!(cleaned4, unrelated);
    }

    #[test]
    fn parse_oa_rusage_parses_valid_and_rejects_malformed_lines() {
        let (u, s, rss) = parse_oa_rusage("noise\nOA_RUSAGE 1.250000 0.050000 48120\n");
        assert!((u.unwrap() - 1250.0).abs() < 1e-6);
        assert!((s.unwrap() - 50.0).abs() < 1e-6);
        assert_eq!(rss, Some(48120));

        let (u2, s2, rss2) = parse_oa_rusage("OA_RUSAGE NaN -1.0 not_a_num\n");
        assert!(u2.is_none());
        assert!(s2.is_none());
        assert!(rss2.is_none());
    }

    #[test]
    fn parse_linux_cpuinfo_handles_x86_and_arm64_fallbacks() {
        let x86 = "processor\t: 0\nmodel\t\t: 97\nmodel name\t: AMD Ryzen 9 7950X\n";
        assert_eq!(
            parse_linux_cpuinfo(x86).as_deref(),
            Some("AMD Ryzen 9 7950X")
        );

        let arm_model = "processor\t: 0\nHardware\t: BCM2835\nModel\t\t: Raspberry Pi 5 Model B\n";
        assert_eq!(
            parse_linux_cpuinfo(arm_model).as_deref(),
            Some("Raspberry Pi 5 Model B")
        );

        let arm_hw = "processor\t: 0\nHardware\t: ARMv8 Neoverse\n";
        assert_eq!(
            parse_linux_cpuinfo(arm_hw).as_deref(),
            Some("ARMv8 Neoverse")
        );
    }

    #[test]
    fn command_exists_in_path_handles_empty_segments_permissions_and_explicit_paths() {
        let tmp = std::env::temp_dir().join(format!(
            "oa_cmd_exists_{}_{}",
            std::process::id(),
            TMP_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let bin_dir = tmp.join("bin");
        fs::create_dir_all(&bin_dir).expect("create bin dir");

        #[cfg(unix)]
        let (exec_name, exec_path, non_exec_name) = {
            use std::os::unix::fs::PermissionsExt;
            let exec_path = bin_dir.join("oa_fake_exec");
            fs::write(&exec_path, "#!/bin/sh\nexit 0\n").expect("write exec");
            fs::set_permissions(&exec_path, fs::Permissions::from_mode(0o755)).expect("chmod +x");

            let non_exec = bin_dir.join("oa_fake_nonexec");
            fs::write(&non_exec, "#!/bin/sh\nexit 0\n").expect("write nonexec");
            fs::set_permissions(&non_exec, fs::Permissions::from_mode(0o644)).expect("chmod -x");

            ("oa_fake_exec", exec_path, Some("oa_fake_nonexec"))
        };

        #[cfg(windows)]
        let (exec_name, exec_path, non_exec_name): (
            &str,
            std::path::PathBuf,
            Option<&str>,
        ) = {
            let exec_path = bin_dir.join("oa_fake_exec.cmd");
            fs::write(&exec_path, "@echo off\r\nexit /b 0\r\n").expect("write cmd");
            ("oa_fake_exec", exec_path, None)
        };

        let sep = if cfg!(windows) { ";" } else { ":" };
        let mut path_with_empty = OsString::new();
        path_with_empty.push(sep);
        path_with_empty.push(bin_dir.as_os_str());
        path_with_empty.push(sep);
        let pathext = OsStr::new(".COM;.EXE;.BAT;.CMD");

        // Empty PATH segments are skipped safely while valid directory still resolves.
        assert!(command_exists_in_path(
            exec_name,
            Some(&path_with_empty),
            Some(pathext)
        ));
        // Empty PATH alone must never resolve anything.
        assert!(!command_exists_in_path(
            exec_name,
            Some(OsStr::new("")),
            Some(pathext)
        ));
        assert!(!command_exists_in_path(
            exec_name,
            Some(OsStr::new(sep)),
            Some(pathext)
        ));
        // Directories must not match as executables.
        assert!(!command_exists_in_path(
            "bin",
            Some(tmp.as_os_str()),
            Some(pathext)
        ));
        // Non-executable file on Unix must be rejected.
        if let Some(non_exec) = non_exec_name {
            assert!(!command_exists_in_path(
                non_exec,
                Some(&path_with_empty),
                Some(pathext)
            ));
        }
        // Explicit path resolves even with PATH=None.
        assert!(command_exists_in_path(
            &exec_path.to_string_lossy(),
            None,
            Some(pathext)
        ));
        // Shell metacharacters are rejected without spawning a shell.
        assert!(!command_exists_in_path(
            "sh; echo injected",
            Some(&path_with_empty),
            Some(pathext)
        ));

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn parse_timeout_secs_accepts_seconds_ms_and_rejects_invalid() {
        assert!((parse_timeout_secs("5").unwrap() - 5.0).abs() < 1e-9);
        assert!((parse_timeout_secs("0.25s").unwrap() - 0.25).abs() < 1e-9);
        assert!((parse_timeout_secs("500ms").unwrap() - 0.5).abs() < 1e-9);
        assert!((parse_timeout_secs(" 1.5S ").unwrap() - 1.5).abs() < 1e-9);
        for bad in ["", "0", "-1", "-0.5s", "0ms", "NaN", "inf", "abc", "99999"] {
            assert!(
                parse_timeout_secs(bad).is_err(),
                "expected error for '{bad}'"
            );
        }
    }

    #[test]
    fn run_command_with_timeout_completes_fast_and_kills_hung_command() {
        let cwd = std::env::temp_dir();
        let fast_cmd = if cfg!(windows) {
            "echo ok"
        } else {
            "printf ok"
        };
        let out = run_command_with_timeout(
            fast_cmd,
            &cwd,
            None,
            true,
            &[],
            Some(Duration::from_secs(5)),
        )
        .expect("fast command should succeed under timeout");
        assert_eq!(out.exit_code, 0);
        assert!(String::from_utf8_lossy(&out.stdout).contains("ok"));

        let slow_cmd = if cfg!(windows) {
            "ping -n 6 127.0.0.1 >nul"
        } else {
            "sleep 5"
        };
        let t0 = Instant::now();
        let err = run_command_with_timeout(
            slow_cmd,
            &cwd,
            None,
            false,
            &[],
            Some(Duration::from_millis(120)),
        )
        .expect_err("slow command must time out");
        assert!(err.contains("timed out after"), "unexpected err: {err}");
        assert!(
            t0.elapsed() < Duration::from_secs(3),
            "timeout kill took too long: {:?}",
            t0.elapsed()
        );

        // Verify ScopedCommandTimeout restores previous value cleanly.
        assert_eq!(default_command_timeout(), None);
        {
            let _guard = ScopedCommandTimeout::from_secs(Some(2.5));
            assert_eq!(default_command_timeout(), Some(Duration::from_millis(2500)));
        }
        assert_eq!(default_command_timeout(), None);
    }

    #[test]
    fn normalize_and_run_prepare_cmd_handles_success_env_and_failures() {
        assert_eq!(
            normalize_prepare_cmd("  echo prep  ").unwrap(),
            "echo prep".to_string()
        );
        assert!(normalize_prepare_cmd("").is_err());
        assert!(normalize_prepare_cmd("   \t\n ").is_err());

        let cwd = std::env::temp_dir();
        assert!(run_prepare_cmd(None, &cwd, &[]).is_ok());
        assert!(run_prepare_cmd(Some("   "), &cwd, &[]).is_ok());

        let env_check = if cfg!(windows) {
            "if \"%OA_PREP_VAL%\"==\"ready\" (exit 0) else (exit 3)"
        } else {
            "test \"$OA_PREP_VAL\" = ready"
        };
        assert!(run_prepare_cmd(
            Some(env_check),
            &cwd,
            &[("OA_PREP_VAL".to_string(), "ready".to_string())]
        )
        .is_ok());

        let fail_cmd = if cfg!(windows) {
            "echo prep-boom 1>&2 && exit 7"
        } else {
            "echo prep-boom >&2; exit 7"
        };
        let err = run_prepare_cmd(Some(fail_cmd), &cwd, &[]).expect_err("failing prepare must err");
        assert!(err.contains("prepare command failed"), "got: {err}");
        assert!(err.contains("exit 7"), "got: {err}");
        assert!(err.contains("prep-boom"), "got: {err}");
    }
}
