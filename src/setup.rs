use std::fs;
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::{json, Map, Value};

const EMBEDDED_SKILL_MD: &str = include_str!("../SKILL.md");

#[derive(Debug, Clone, Serialize)]
pub struct SetupAction {
    pub agent: String,
    pub config_path: String,
    pub skill_path: Option<String>,
    pub status: String,
}

fn home_dir() -> Result<PathBuf, String> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .ok_or_else(|| "could not determine home directory (HOME / USERPROFILE unset)".to_string())
}

fn current_oa_binary() -> Result<String, String> {
    let exe = std::env::current_exe()
        .map_err(|e| format!("failed to locate current oa executable: {e}"))?;
    Ok(exe.to_string_lossy().to_string())
}

fn backup_file(path: &Path) -> Result<(), String> {
    if path.exists() {
        let mut bak = path.as_os_str().to_os_string();
        bak.push(".oa.bak");
        fs::copy(path, PathBuf::from(bak))
            .map_err(|e| format!("failed to back up '{}': {e}", path.display()))?;
    }
    Ok(())
}

fn patch_json_mcp_config(path: &Path, oa_bin: &str, dry_run: bool) -> Result<String, String> {
    let mut root: Value = if path.exists() {
        let raw = fs::read_to_string(path)
            .map_err(|e| format!("failed to read '{}': {e}", path.display()))?;
        if raw.trim().is_empty() {
            json!({})
        } else {
            serde_json::from_str(&raw)
                .map_err(|e| format!("failed to parse JSON '{}': {e}", path.display()))?
        }
    } else {
        json!({})
    };

    let obj = root
        .as_object_mut()
        .ok_or_else(|| format!("'{}' is not a JSON object", path.display()))?;

    let servers = obj
        .entry("mcpServers".to_string())
        .or_insert_with(|| Value::Object(Map::new()));
    let servers_obj = servers
        .as_object_mut()
        .ok_or_else(|| format!("'mcpServers' in '{}' is not an object", path.display()))?;

    servers_obj.insert(
        "oa".to_string(),
        json!({
            "command": oa_bin,
            "args": ["mcp"]
        }),
    );

    if dry_run {
        return Ok("would update mcpServers.oa".to_string());
    }

    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create '{}': {e}", parent.display()))?;
    }
    backup_file(path)?;
    let formatted =
        serde_json::to_string_pretty(&root).map_err(|e| format!("failed to format JSON: {e}"))?;
    fs::write(path, format!("{formatted}\n"))
        .map_err(|e| format!("failed to write '{}': {e}", path.display()))?;
    Ok("updated mcpServers.oa (backup saved to .oa.bak)".to_string())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MultilineKind {
    Basic,
    Literal,
}

#[derive(Debug, PartialEq, Eq)]
enum TomlHeader {
    Table(Vec<String>),
    ArrayTable(Vec<String>),
}

fn scan_toml_line_state(line: &str, state: &mut Option<MultilineKind>) -> i32 {
    let bytes = line.as_bytes();
    let mut i = 0;
    let mut bracket_delta = 0i32;

    while i < bytes.len() {
        match *state {
            Some(MultilineKind::Basic) => {
                if bytes[i] == b'\\' {
                    i += 2;
                } else if bytes[i..].starts_with(b"\"\"\"") {
                    let mut quotes = 0;
                    while i + quotes < bytes.len() && bytes[i + quotes] == b'"' && quotes < 5 {
                        quotes += 1;
                    }
                    i += quotes;
                    *state = None;
                } else {
                    i += 1;
                }
            }
            Some(MultilineKind::Literal) => {
                if bytes[i..].starts_with(b"'''") {
                    let mut quotes = 0;
                    while i + quotes < bytes.len() && bytes[i + quotes] == b'\'' && quotes < 5 {
                        quotes += 1;
                    }
                    i += quotes;
                    *state = None;
                } else {
                    i += 1;
                }
            }
            None => match bytes[i] {
                b'#' => break,
                b'"' if bytes[i..].starts_with(b"\"\"\"") => {
                    i += 3;
                    *state = Some(MultilineKind::Basic);
                }
                b'\'' if bytes[i..].starts_with(b"'''") => {
                    i += 3;
                    *state = Some(MultilineKind::Literal);
                }
                b'"' => {
                    i += 1;
                    while i < bytes.len() {
                        if bytes[i] == b'\\' {
                            i += 2;
                        } else if bytes[i] == b'"' {
                            i += 1;
                            break;
                        } else {
                            i += 1;
                        }
                    }
                }
                b'\'' => {
                    i += 1;
                    while i < bytes.len() {
                        if bytes[i] == b'\'' {
                            i += 1;
                            break;
                        }
                        i += 1;
                    }
                }
                b'[' => {
                    bracket_delta += 1;
                    i += 1;
                }
                b']' => {
                    bracket_delta -= 1;
                    i += 1;
                }
                _ => i += 1,
            },
        }
    }

    bracket_delta
}

fn parse_toml_key_segment(input: &str) -> Option<(String, &str)> {
    let s = input.trim_start();
    if let Some(after_open) = s.strip_prefix('"') {
        let mut out = String::new();
        let mut chars = after_open.char_indices();
        while let Some((idx, ch)) = chars.next() {
            match ch {
                '\\' => {
                    let (_, esc) = chars.next()?;
                    match esc {
                        '"' => out.push('"'),
                        '\\' => out.push('\\'),
                        'n' => out.push('\n'),
                        'r' => out.push('\r'),
                        't' => out.push('\t'),
                        other => out.push(other),
                    }
                }
                '"' => return Some((out, &after_open[idx + 1..])),
                other => out.push(other),
            }
        }
        None
    } else if let Some(after_open) = s.strip_prefix('\'') {
        let close = after_open.find('\'')?;
        Some((after_open[..close].to_string(), &after_open[close + 1..]))
    } else {
        let len = s
            .bytes()
            .take_while(|b| b.is_ascii_alphanumeric() || *b == b'-' || *b == b'_')
            .count();
        if len == 0 {
            return None;
        }
        Some((s[..len].to_string(), &s[len..]))
    }
}

fn parse_toml_header(line: &str) -> Option<TomlHeader> {
    let trimmed = line.trim_start_matches('\u{feff}').trim();
    if !trimmed.starts_with('[') {
        return None;
    }

    let (is_array, mut rest) = if let Some(r) = trimmed.strip_prefix("[[") {
        (true, r)
    } else {
        (false, &trimmed[1..])
    };

    let (first, next) = parse_toml_key_segment(rest)?;
    let mut segments = vec![first];
    rest = next;

    loop {
        rest = rest.trim_start();
        if let Some(after_dot) = rest.strip_prefix('.') {
            let (seg, next) = parse_toml_key_segment(after_dot)?;
            segments.push(seg);
            rest = next;
        } else {
            break;
        }
    }

    let after = if is_array {
        rest.strip_prefix("]]")?
    } else {
        rest.strip_prefix(']')?
    };
    let after = after.trim_start();
    if !after.is_empty() && !after.starts_with('#') {
        return None;
    }

    Some(if is_array {
        TomlHeader::ArrayTable(segments)
    } else {
        TomlHeader::Table(segments)
    })
}

fn is_oa_mcp_header(header: &TomlHeader) -> bool {
    matches!(
        header,
        TomlHeader::Table(segs) if segs.len() == 2 && segs[0] == "mcp_servers" && segs[1] == "oa"
    )
}

fn parse_toml_assignment_key(line: &str) -> Option<(String, &str)> {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with('[') {
        return None;
    }
    let (key, rest) = parse_toml_key_segment(trimmed)?;
    let rhs = rest.trim_start().strip_prefix('=')?;
    Some((key, rhs))
}

fn consume_toml_value_lines(lines: &[&str], idx: &mut usize, end_idx: usize, rhs: &str) {
    let mut ml_state = None;
    let mut depth = scan_toml_line_state(rhs, &mut ml_state).max(0);
    while (*idx + 1) < end_idx && (ml_state.is_some() || depth > 0) {
        *idx += 1;
        depth = (depth + scan_toml_line_state(lines[*idx], &mut ml_state)).max(0);
    }
}

pub(crate) fn codex_has_oa_mcp(content: &str) -> bool {
    let mut ml_state = None;
    let mut bracket_depth = 0i32;
    for line in content.lines() {
        let in_value = ml_state.is_some() || bracket_depth > 0;
        if !in_value {
            if let Some(header) = parse_toml_header(line) {
                if is_oa_mcp_header(&header) {
                    return true;
                }
            }
        }
        bracket_depth = (bracket_depth + scan_toml_line_state(line, &mut ml_state)).max(0);
    }
    false
}

fn patch_codex_toml_content(existing: &str, oa_bin: &str) -> (String, bool) {
    let eol = if existing.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let escaped = oa_bin.replace('\\', "\\\\").replace('"', "\\\"");
    let command_line = format!("command = \"{escaped}\"");
    let args_line = "args = [\"mcp\"]".to_string();

    let lines: Vec<&str> = existing.lines().collect();
    let mut ml_state = None;
    let mut bracket_depth = 0i32;
    let mut start_idx = None;
    let mut end_idx = lines.len();

    for (idx, line) in lines.iter().enumerate() {
        let in_value = ml_state.is_some() || bracket_depth > 0;
        if !in_value {
            if let Some(header) = parse_toml_header(line) {
                if start_idx.is_none() {
                    if is_oa_mcp_header(&header) {
                        start_idx = Some(idx);
                    }
                } else {
                    end_idx = idx;
                    break;
                }
            }
        }
        bracket_depth = (bracket_depth + scan_toml_line_state(line, &mut ml_state)).max(0);
    }

    let Some(start_idx) = start_idx else {
        if existing.trim().is_empty() {
            return (
                format!("[mcp_servers.oa]{eol}{command_line}{eol}{args_line}{eol}"),
                false,
            );
        }
        let mut updated = existing.to_string();
        if !updated.ends_with('\n') {
            updated.push_str(eol);
        }
        if !updated.ends_with("\n\n") && !updated.ends_with("\r\n\r\n") {
            updated.push_str(eol);
        }
        updated.push_str(&format!(
            "[mcp_servers.oa]{eol}{command_line}{eol}{args_line}{eol}"
        ));
        return (updated, false);
    };

    let mut section_out = Vec::new();
    let mut section_ml_state = None;
    let mut section_depth = 0i32;
    let mut replaced_command = false;
    let mut replaced_args = false;
    let mut last_content_out_idx = 0usize;

    let mut idx = start_idx + 1;
    while idx < end_idx {
        let line = lines[idx];
        let in_value = section_ml_state.is_some() || section_depth > 0;
        if !in_value {
            if let Some((key, rhs)) = parse_toml_assignment_key(line) {
                if key == "command" {
                    consume_toml_value_lines(&lines, &mut idx, end_idx, rhs);
                    if !replaced_command {
                        section_out.push(command_line.clone());
                        replaced_command = true;
                        last_content_out_idx = section_out.len();
                    }
                    idx += 1;
                    continue;
                }
                if key == "args" {
                    consume_toml_value_lines(&lines, &mut idx, end_idx, rhs);
                    if !replaced_args {
                        section_out.push(args_line.clone());
                        replaced_args = true;
                        last_content_out_idx = section_out.len();
                    }
                    idx += 1;
                    continue;
                }
            }
        }

        section_depth = (section_depth + scan_toml_line_state(line, &mut section_ml_state)).max(0);
        section_out.push(line.to_string());
        let trimmed = line.trim();
        if in_value || (!trimmed.is_empty() && !trimmed.starts_with('#')) {
            last_content_out_idx = section_out.len();
        }
        idx += 1;
    }

    let mut missing = Vec::new();
    if !replaced_command {
        missing.push(command_line);
    }
    if !replaced_args {
        missing.push(args_line);
    }
    if !missing.is_empty() {
        section_out.splice(last_content_out_idx..last_content_out_idx, missing);
    }

    let mut out_lines: Vec<String> = lines[..=start_idx]
        .iter()
        .map(|s| (*s).to_string())
        .collect();
    out_lines.extend(section_out);
    out_lines.extend(lines[end_idx..].iter().map(|s| (*s).to_string()));

    let mut rendered = out_lines.join(eol);
    rendered.push_str(eol);
    (rendered, true)
}

fn patch_codex_toml(path: &Path, oa_bin: &str, dry_run: bool) -> Result<String, String> {
    let existing = if path.exists() {
        fs::read_to_string(path).map_err(|e| format!("failed to read '{}': {e}", path.display()))?
    } else {
        String::new()
    };

    let (updated, updated_existing) = patch_codex_toml_content(&existing, oa_bin);

    if dry_run {
        return Ok(if updated_existing {
            "would update [mcp_servers.oa]".to_string()
        } else {
            "would append [mcp_servers.oa] block".to_string()
        });
    }

    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create '{}': {e}", parent.display()))?;
    }
    backup_file(path)?;
    fs::write(path, updated).map_err(|e| format!("failed to write '{}': {e}", path.display()))?;
    Ok(if updated_existing {
        "updated [mcp_servers.oa] (backup saved to .oa.bak)".to_string()
    } else {
        "appended [mcp_servers.oa] (backup saved to .oa.bak)".to_string()
    })
}

fn install_skill(skill_path: &Path, dry_run: bool) -> Result<(), String> {
    if dry_run {
        return Ok(());
    }
    if let Some(parent) = skill_path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create '{}': {e}", parent.display()))?;
    }
    fs::write(skill_path, EMBEDDED_SKILL_MD)
        .map_err(|e| format!("failed to write '{}': {e}", skill_path.display()))
}

pub(crate) struct AgentTarget {
    pub(crate) id: &'static str,
    pub(crate) label: &'static str,
    pub(crate) detect_dir: PathBuf,
    pub(crate) config_path: PathBuf,
    pub(crate) skill_path: PathBuf,
    pub(crate) is_toml: bool,
}

pub(crate) fn discover_targets(home: &Path) -> Vec<AgentTarget> {
    vec![
        AgentTarget {
            id: "claude",
            label: "Claude Code",
            detect_dir: home.join(".claude"),
            config_path: home.join(".claude.json"),
            skill_path: home
                .join(".claude")
                .join("skills")
                .join("oa")
                .join("SKILL.md"),
            is_toml: false,
        },
        AgentTarget {
            id: "antigravity",
            label: "Antigravity",
            detect_dir: home.join(".gemini").join("antigravity"),
            config_path: home
                .join(".gemini")
                .join("antigravity")
                .join("mcp_config.json"),
            skill_path: home
                .join(".gemini")
                .join("config")
                .join("skills")
                .join("oa")
                .join("SKILL.md"),
            is_toml: false,
        },
        AgentTarget {
            id: "cursor",
            label: "Cursor",
            detect_dir: home.join(".cursor"),
            config_path: home.join(".cursor").join("mcp.json"),
            skill_path: home
                .join(".cursor")
                .join("skills")
                .join("oa")
                .join("SKILL.md"),
            is_toml: false,
        },
        AgentTarget {
            id: "gemini",
            label: "Gemini CLI",
            detect_dir: home.join(".gemini"),
            config_path: home.join(".gemini").join("settings.json"),
            skill_path: home
                .join(".gemini")
                .join("skills")
                .join("oa")
                .join("SKILL.md"),
            is_toml: false,
        },
        AgentTarget {
            id: "codex",
            label: "Codex",
            detect_dir: home.join(".codex"),
            config_path: home.join(".codex").join("config.toml"),
            skill_path: home
                .join(".codex")
                .join("skills")
                .join("oa")
                .join("SKILL.md"),
            is_toml: true,
        },
    ]
}

fn validate_agent_filter(agent_filter: &str) -> Result<String, String> {
    let filter = agent_filter.to_ascii_lowercase();
    if matches!(
        filter.as_str(),
        "all" | "claude" | "antigravity" | "cursor" | "gemini" | "codex"
    ) {
        Ok(filter)
    } else {
        Err(format!(
            "unknown --agent '{agent_filter}': expected one of all, claude, antigravity, cursor, gemini, codex"
        ))
    }
}

/// Registers the `oa` MCP server and `SKILL.md` for detected or explicitly chosen coding agents
/// rooted at `home`, using `oa_bin` as the MCP server command path.
pub fn run_setup_in(
    home: &Path,
    oa_bin: &str,
    agent_filter: &str,
    dry_run: bool,
) -> Result<Vec<SetupAction>, String> {
    let filter = validate_agent_filter(agent_filter)?;
    let targets = discover_targets(home);

    let mut actions = Vec::new();
    for target in targets {
        let explicit = filter == target.id;
        if filter != "all" && !explicit {
            continue;
        }
        let detected = target.detect_dir.exists() || target.config_path.exists();
        if !explicit && !detected {
            continue;
        }

        let status = if target.is_toml {
            patch_codex_toml(&target.config_path, oa_bin, dry_run)?
        } else {
            patch_json_mcp_config(&target.config_path, oa_bin, dry_run)?
        };

        install_skill(&target.skill_path, dry_run)?;
        let skill_str = Some(target.skill_path.to_string_lossy().to_string());

        actions.push(SetupAction {
            agent: target.label.to_string(),
            config_path: target.config_path.to_string_lossy().to_string(),
            skill_path: skill_str,
            status,
        });
    }

    Ok(actions)
}

/// Registers the `oa` MCP server and `SKILL.md` for detected or explicitly chosen coding agents.
pub fn run_setup(agent_filter: &str, dry_run: bool) -> Result<Vec<SetupAction>, String> {
    validate_agent_filter(agent_filter)?;
    let home = home_dir()?;
    let oa_bin = current_oa_binary()?;
    run_setup_in(&home, &oa_bin, agent_filter, dry_run)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

    struct TempHome {
        path: PathBuf,
    }

    impl TempHome {
        fn new(label: &str) -> Self {
            let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "oa_setup_test_{label}_{}_{}",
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

    #[test]
    fn installs_mcp_and_skill_for_all_five_agents() {
        let home = TempHome::new("all_five");
        for dir in [
            &[".claude"][..],
            &[".gemini", "antigravity"][..],
            &[".cursor"][..],
            &[".gemini"][..],
            &[".codex"][..],
        ] {
            fs::create_dir_all(home.join(dir)).unwrap();
        }

        let actions = run_setup_in(&home.path, "/opt/bin/oa", "all", false).expect("setup all");
        assert_eq!(actions.len(), 5);

        let expected_skills = [
            home.join(&[".claude", "skills", "oa", "SKILL.md"]),
            home.join(&[".gemini", "config", "skills", "oa", "SKILL.md"]),
            home.join(&[".cursor", "skills", "oa", "SKILL.md"]),
            home.join(&[".gemini", "skills", "oa", "SKILL.md"]),
            home.join(&[".codex", "skills", "oa", "SKILL.md"]),
        ];
        for (action, expected_skill) in actions.iter().zip(expected_skills.iter()) {
            assert_eq!(
                action.skill_path.as_deref().map(Path::new),
                Some(expected_skill.as_path())
            );
            let skill_content = fs::read_to_string(expected_skill).expect("read installed skill");
            assert_eq!(skill_content, EMBEDDED_SKILL_MD);
        }

        for json_cfg in [
            home.join(&[".claude.json"]),
            home.join(&[".gemini", "antigravity", "mcp_config.json"]),
            home.join(&[".cursor", "mcp.json"]),
            home.join(&[".gemini", "settings.json"]),
        ] {
            let parsed: Value =
                serde_json::from_str(&fs::read_to_string(&json_cfg).unwrap()).unwrap();
            assert_eq!(parsed["mcpServers"]["oa"]["command"], "/opt/bin/oa");
            assert_eq!(parsed["mcpServers"]["oa"]["args"], json!(["mcp"]));
        }

        let codex_cfg = fs::read_to_string(home.join(&[".codex", "config.toml"])).unwrap();
        assert!(codex_has_oa_mcp(&codex_cfg));
        assert!(codex_cfg.contains("command = \"/opt/bin/oa\""));
        assert!(codex_cfg.contains("args = [\"mcp\"]"));
    }

    #[test]
    fn explicit_agent_configures_each_supported_agent_without_detect_dir() {
        for (agent, expected_label, expected_skill) in [
            (
                "claude",
                "Claude Code",
                &[".claude", "skills", "oa", "SKILL.md"][..],
            ),
            (
                "Antigravity",
                "Antigravity",
                &[".gemini", "config", "skills", "oa", "SKILL.md"][..],
            ),
            (
                "cursor",
                "Cursor",
                &[".cursor", "skills", "oa", "SKILL.md"][..],
            ),
            (
                "GEMINI",
                "Gemini CLI",
                &[".gemini", "skills", "oa", "SKILL.md"][..],
            ),
            (
                "codex",
                "Codex",
                &[".codex", "skills", "oa", "SKILL.md"][..],
            ),
        ] {
            let home = TempHome::new(&format!("explicit_{}", agent.to_ascii_lowercase()));
            let actions = run_setup_in(&home.path, "/usr/local/bin/oa", agent, false)
                .expect("explicit setup");
            assert_eq!(actions.len(), 1);
            assert_eq!(actions[0].agent, expected_label);
            let skill_file = home.join(expected_skill);
            assert_eq!(
                actions[0].skill_path.as_deref().map(Path::new),
                Some(skill_file.as_path())
            );
            assert!(skill_file.exists(), "missing SKILL.md for {agent}");
            assert_eq!(fs::read_to_string(&skill_file).unwrap(), EMBEDDED_SKILL_MD);
        }
    }

    #[test]
    fn rejects_unknown_agent_filter() {
        let home = TempHome::new("unknown_agent");
        for bad in ["typo", "", "vscode", "claude-code"] {
            let err = run_setup_in(&home.path, "/bin/oa", bad, false)
                .expect_err("unknown agent must fail");
            assert!(
                err.contains("unknown --agent"),
                "unexpected error for '{bad}': {err}"
            );
            assert!(
                err.contains("codex"),
                "error should list valid agents: {err}"
            );
        }
        let cli_err = run_setup("typo", true).expect_err("run_setup should also reject typo");
        assert!(cli_err.contains("unknown --agent 'typo'"));
    }

    #[test]
    fn all_filter_returns_empty_when_no_agents_detected() {
        let home = TempHome::new("none_detected");
        let actions = run_setup_in(&home.path, "/bin/oa", "all", false).expect("empty ok");
        assert!(actions.is_empty());
    }

    #[test]
    fn dry_run_does_not_write_files_or_backups() {
        let home = TempHome::new("dry_run");
        let actions = run_setup_in(&home.path, "/bin/oa", "codex", true).expect("dry run");
        assert_eq!(actions.len(), 1);
        assert!(actions[0].status.contains("would append"));
        assert!(actions[0].skill_path.is_some());
        assert!(!home.join(&[".codex"]).exists());

        fs::create_dir_all(home.join(&[".codex"])).unwrap();
        let cfg_path = home.join(&[".codex", "config.toml"]);
        let orig = "[mcp_servers.oa]\ncommand = \"/old/oa\"\nargs = [\"mcp\"]\n";
        fs::write(&cfg_path, orig).unwrap();

        let actions = run_setup_in(&home.path, "/new/oa", "codex", true).expect("dry run update");
        assert_eq!(actions.len(), 1);
        assert!(actions[0].status.contains("would update"));
        assert_eq!(fs::read_to_string(&cfg_path).unwrap(), orig);
        assert!(!home.join(&[".codex", "config.toml.oa.bak"]).exists());
        assert!(!home.join(&[".codex", "skills", "oa", "SKILL.md"]).exists());
    }

    #[test]
    fn codex_ignores_commented_header_and_appends_active_section_with_backup() {
        let home = TempHome::new("codex_commented");
        fs::create_dir_all(home.join(&[".codex"])).unwrap();
        let cfg_path = home.join(&[".codex", "config.toml"]);
        let orig =
            "model = \"o3\"\n\n# [mcp_servers.oa]\n# command = \"/stale/oa\"\n# args = [\"mcp\"]\n";
        fs::write(&cfg_path, orig).unwrap();

        let actions =
            run_setup_in(&home.path, "/usr/local/bin/oa", "codex", false).expect("codex setup");
        assert_eq!(actions.len(), 1);
        assert!(actions[0].status.contains("appended [mcp_servers.oa]"));

        let bak_path = home.join(&[".codex", "config.toml.oa.bak"]);
        assert_eq!(fs::read_to_string(&bak_path).unwrap(), orig);

        let updated = fs::read_to_string(&cfg_path).unwrap();
        assert!(updated.contains("# [mcp_servers.oa]"));
        assert!(updated
            .contains("\n[mcp_servers.oa]\ncommand = \"/usr/local/bin/oa\"\nargs = [\"mcp\"]\n"));
        assert!(codex_has_oa_mcp(&updated));
    }

    #[test]
    fn codex_updates_stale_path_preserves_siblings_and_saves_backup() {
        let home = TempHome::new("codex_update");
        fs::create_dir_all(home.join(&[".codex"])).unwrap();
        let cfg_path = home.join(&[".codex", "config.toml"]);
        let orig = "\
model = \"o3\"

[mcp_servers.oa]
command = \"/old/path/oa\"
args = [
  \"old-arg\",
]
startup_timeout_sec = 30

# Comment for next server
[mcp_servers.other]
command = \"/usr/bin/other\"
args = [\"serve\"]
";
        fs::write(&cfg_path, orig).unwrap();

        let actions =
            run_setup_in(&home.path, "/new/path/oa", "codex", false).expect("codex update");
        assert_eq!(actions.len(), 1);
        assert!(actions[0].status.contains("updated [mcp_servers.oa]"));

        let bak = fs::read_to_string(home.join(&[".codex", "config.toml.oa.bak"])).unwrap();
        assert_eq!(bak, orig);

        let updated = fs::read_to_string(&cfg_path).unwrap();
        assert!(updated.contains("command = \"/new/path/oa\""));
        assert!(!updated.contains("/old/path/oa"));
        assert!(updated.contains("args = [\"mcp\"]"));
        assert!(!updated.contains("old-arg"));
        assert!(updated.contains("startup_timeout_sec = 30"));
        assert!(updated.contains("# Comment for next server"));
        assert!(updated.contains("[mcp_servers.other]\ncommand = \"/usr/bin/other\""));
        assert_eq!(updated.matches("[mcp_servers.oa]").count(), 1);
    }

    #[test]
    fn codex_handles_multiline_strings_quoted_header_and_subtables() {
        let home = TempHome::new("codex_edge");
        fs::create_dir_all(home.join(&[".codex"])).unwrap();
        let cfg_path = home.join(&[".codex", "config.toml"]);
        let orig = "\
prompt = \"\"\"
[mcp_servers.oa]
command = \"/fake/inside/string\"
\"\"\"

[mcp_servers.\"oa\"] # managed
command = '/old/oa'

[mcp_servers.oa.env]
RUST_LOG = \"debug\"
";
        fs::write(&cfg_path, orig).unwrap();

        let actions =
            run_setup_in(&home.path, r"C:\Tools\oa.exe", "codex", false).expect("codex edge");
        assert_eq!(actions.len(), 1);
        assert!(actions[0].status.contains("updated [mcp_servers.oa]"));

        let updated = fs::read_to_string(&cfg_path).unwrap();
        assert!(updated.contains("command = \"/fake/inside/string\""));
        assert!(updated.contains("[mcp_servers.\"oa\"] # managed"));
        assert!(updated.contains(r#"command = "C:\\Tools\\oa.exe""#));
        assert!(updated.contains("args = [\"mcp\"]"));
        assert!(updated.contains("[mcp_servers.oa.env]\nRUST_LOG = \"debug\""));
    }

    #[test]
    fn json_patch_updates_existing_oa_and_saves_backup() {
        let home = TempHome::new("json_update");
        fs::create_dir_all(home.join(&[".cursor"])).unwrap();
        let cfg_path = home.join(&[".cursor", "mcp.json"]);
        let orig = r#"{"mcpServers":{"other":{"command":"other"},"oa":{"command":"/old/oa","args":["mcp"]}}}"#;
        fs::write(&cfg_path, orig).unwrap();

        run_setup_in(&home.path, "/new/oa", "cursor", false).expect("cursor update");

        let bak = fs::read_to_string(home.join(&[".cursor", "mcp.json.oa.bak"])).unwrap();
        assert_eq!(bak, orig);

        let parsed: Value = serde_json::from_str(&fs::read_to_string(&cfg_path).unwrap()).unwrap();
        assert_eq!(parsed["mcpServers"]["other"]["command"], "other");
        assert_eq!(parsed["mcpServers"]["oa"]["command"], "/new/oa");
        assert_eq!(parsed["mcpServers"]["oa"]["args"], json!(["mcp"]));
    }
}
