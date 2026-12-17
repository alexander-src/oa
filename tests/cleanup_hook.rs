use std::fs;
use std::path::PathBuf;
use std::process::Command;

use oa::runner::{normalize_cleanup_cmd, run_cleanup_cmd, run_command_with_hooks};
use oa::suite::{list_suite, render_suite_list_text, run_suite, SuiteRunParams};

const OA: &str = env!("CARGO_BIN_EXE_oa");

fn python_bin() -> &'static str {
    if oa::runner::command_exists("python3") {
        "python3"
    } else {
        "python"
    }
}

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("oa_cleanup_{name}_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn runner_cleanup_normalizes_runs_after_success_and_preserves_bench_errors() {
    assert_eq!(
        normalize_cleanup_cmd("  echo clean  ").unwrap(),
        "echo clean"
    );
    assert!(normalize_cleanup_cmd("").is_err());
    assert!(normalize_cleanup_cmd("  \t\n ").is_err());

    let dir = temp_dir("runner");
    assert!(run_cleanup_cmd(None, &dir, &[]).is_ok());
    assert!(run_cleanup_cmd(Some("   "), &dir, &[]).is_ok());

    let py = python_bin();
    fs::write(
        dir.join("step.py"),
        "import pathlib, sys\nwith open('events.log', 'a', encoding='utf-8', newline='\\n') as f:\n    f.write(sys.argv[1] + '\\n')\nif len(sys.argv) > 2:\n    sys.stderr.write(sys.argv[2] + '\\n')\n    sys.exit(int(sys.argv[3]))\n",
    )
    .unwrap();

    // Order is strictly prepare -> cmd -> cleanup.
    let out = run_command_with_hooks(
        &format!("{py} step.py cmd"),
        &dir,
        None,
        false,
        &[],
        Some(&format!("{py} step.py prep")),
        Some(&format!("{py} step.py clean")),
    )
    .unwrap();
    assert_eq!(out.exit_code, 0);
    assert_eq!(
        fs::read_to_string(dir.join("events.log"))
            .unwrap()
            .lines()
            .collect::<Vec<_>>(),
        vec!["prep", "cmd", "clean"]
    );

    // When cmd succeeds and cleanup fails, return Err naming cleanup.
    let err = run_command_with_hooks(
        &format!("{py} step.py ok"),
        &dir,
        None,
        false,
        &[],
        None,
        Some(&format!("{py} step.py clean_fail clean-boom 9")),
    )
    .unwrap_err();
    assert!(
        err.contains("cleanup command failed") && err.contains("clean-boom"),
        "err={err}"
    );

    // When cmd exits non-zero, cleanup still runs best-effort and cmd's exit code is preserved.
    let fail_out = run_command_with_hooks(
        &format!("{py} step.py cmd_fail bench-boom 5"),
        &dir,
        None,
        false,
        &[],
        None,
        Some(&format!("{py} step.py clean_after_fail clean-boom 9")),
    )
    .unwrap();
    assert_eq!(fail_out.exit_code, 5);
    assert!(fs::read_to_string(dir.join("events.log"))
        .unwrap()
        .lines()
        .any(|line| line == "clean_after_fail"));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn cli_and_suite_cleanup_hook_removes_leftover_state_every_iteration() {
    let dir = temp_dir("cli_suite");
    let py = python_bin();

    // Benchmark creates a lock file and fails if the previous iteration's lock file still exists.
    fs::write(
        dir.join("work.py"),
        "import pathlib, sys\np = pathlib.Path(sys.argv[1])\nif p.exists():\n    sys.stderr.write('stale lock\\n')\n    sys.exit(6)\np.write_text('locked', encoding='utf-8')\nprint('ok')\n",
    )
    .unwrap();
    fs::write(
        dir.join("clean.py"),
        "import pathlib, sys\np = pathlib.Path(sys.argv[1])\nif p.exists():\n    p.unlink()\nwith open(sys.argv[2], 'a', encoding='utf-8') as f:\n    f.write('1\\n')\n",
    )
    .unwrap();

    // 1. Empty --cleanup is rejected.
    let bad = Command::new(OA)
        .current_dir(&dir)
        .args(["compare", "--cleanup", "   ", "echo a", "echo b"])
        .output()
        .unwrap();
    assert_ne!(bad.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&bad.stderr).contains("--cleanup"));

    // 2. oa compare --cleanup (2 probes + 2*1 warmups + 2*3 measured = 10 runs).
    let cmp = Command::new(OA)
        .current_dir(&dir)
        .args([
            "compare",
            &format!("{py} work.py lock.txt"),
            &format!("{py} work.py lock.txt"),
            "--warmup",
            "1",
            "--pairs",
            "3",
            "--cleanup",
            &format!("{py} clean.py lock.txt count.log"),
        ])
        .output()
        .unwrap();
    assert_eq!(
        cmp.status.code(),
        Some(0),
        "stdout={}\nstderr={}",
        String::from_utf8_lossy(&cmp.stdout),
        String::from_utf8_lossy(&cmp.stderr)
    );
    assert!(!dir.join("lock.txt").exists());
    assert_eq!(
        fs::read_to_string(dir.join("count.log"))
            .unwrap()
            .lines()
            .count(),
        10
    );

    // 3. oa.toml suite default + per-bench override (using relative paths for Windows cmd.exe).
    let cfg_path = dir.join("oa.toml");
    fs::write(
        &cfg_path,
        format!(
            "[defaults]\nruns = 3\nwarmup = 1\ncleanup = \"{py} clean.py lock_a.txt log_a.txt\"\n\n\
             [[bench]]\nname = \"inherits_default\"\nbaseline = \"{py} work.py lock_a.txt\"\ncandidate = \"{py} work.py lock_a.txt\"\n\n\
             [[bench]]\nname = \"overrides_cleanup\"\nbaseline = \"{py} work.py lock_b.txt\"\ncandidate = \"{py} work.py lock_b.txt\"\ncleanup = \"{py} clean.py lock_b.txt log_b.txt\"\n"
        ),
    )
    .unwrap();

    let listed = list_suite(&cfg_path.to_string_lossy(), &[], &[]).unwrap();
    assert!(listed.benches[0]
        .cleanup
        .as_deref()
        .unwrap()
        .contains("lock_a.txt"));
    assert!(listed.benches[1]
        .cleanup
        .as_deref()
        .unwrap()
        .contains("lock_b.txt"));
    assert!(render_suite_list_text(&listed).contains("cleanup  :"));

    let rep = run_suite(SuiteRunParams {
        config_path: cfg_path.to_string_lossy().into_owned(),
        ..Default::default()
    })
    .unwrap();
    assert!(rep.passed, "suite failed: {rep:?}");
    assert!(!dir.join("lock_a.txt").exists());
    assert!(!dir.join("lock_b.txt").exists());
    assert_eq!(
        fs::read_to_string(dir.join("log_a.txt"))
            .unwrap()
            .lines()
            .count(),
        10
    );
    assert_eq!(
        fs::read_to_string(dir.join("log_b.txt"))
            .unwrap()
            .lines()
            .count(),
        10
    );

    // 4. All 4 shell completion scripts include cleanup.
    for shell in ["bash", "zsh", "fish", "powershell"] {
        let out = Command::new(OA)
            .args(["completions", shell])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(0));
        let txt = String::from_utf8(out.stdout).unwrap();
        assert!(
            txt.contains("cleanup"),
            "{shell} completions missing cleanup"
        );
    }

    let _ = fs::remove_dir_all(&dir);
}
