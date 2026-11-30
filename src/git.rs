use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::sha256::Sha256;

static INDEX_SEQ: AtomicU64 = AtomicU64::new(0);

fn git_cmd(root: &Path, args: &[&str]) -> Result<String, String> {
    let output = Command::new("git")
        .args(["-c", "core.quotepath=false"])
        .args(args)
        .current_dir(root)
        .output()
        .map_err(|e| format!("failed to run git {}: {e}", args.join(" ")))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(format!("git {} failed: {stderr}", args.join(" ")));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

pub fn repo_root(dir: &Path) -> Result<PathBuf, String> {
    let out = git_cmd(dir, &["rev-parse", "--show-toplevel"])?;
    Ok(PathBuf::from(out))
}

pub fn head_sha(root: &Path) -> Result<String, String> {
    git_cmd(root, &["rev-parse", "HEAD"])
}

pub fn resolve_rev(root: &Path, rev: &str) -> Result<String, String> {
    git_cmd(root, &["rev-parse", "--verify", rev])
}

pub fn has_uncommitted_tracked_changes(root: &Path) -> Result<bool, String> {
    let out = git_cmd(root, &["status", "--porcelain", "--untracked-files=no"])?;
    Ok(!out.is_empty())
}

fn is_ignored_artifact(rel: &str) -> bool {
    rel.starts_with(".oa/")
        || rel.starts_with(".oa\\")
        || rel == ".oa"
        || rel.ends_with(".pyc")
        || rel.ends_with(".pyo")
        || rel.split(['/', '\\']).any(|seg| seg == "__pycache__")
}

pub fn changed_files_vs_ref(root: &Path, git_ref: &str) -> Result<Vec<String>, String> {
    let out = git_cmd(root, &["diff", "--name-only", git_ref])?;
    let mut files: Vec<String> = out
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !is_ignored_artifact(l))
        .map(str::to_string)
        .collect();
    let untracked = git_cmd(
        root,
        &[
            "ls-files",
            "--others",
            "--exclude-standard",
            "--",
            ".",
            ":!.oa",
        ],
    )?;
    for line in untracked.lines() {
        let trimmed = line.trim();
        if !trimmed.is_empty() && !is_ignored_artifact(trimmed) {
            files.push(trimmed.to_string());
        }
    }
    files.sort();
    files.dedup();
    Ok(files)
}

/// Computes a deterministic SHA-256 fingerprint of the current working tree (excluding `.oa/`).
pub fn working_tree_fingerprint(root: &Path) -> Result<String, String> {
    let head = head_sha(root)?;
    let diff = git_cmd(root, &["diff", "HEAD", "--", ".", ":!.oa"])?;
    let untracked = git_cmd(
        root,
        &[
            "ls-files",
            "--others",
            "--exclude-standard",
            "--",
            ".",
            ":!.oa",
        ],
    )?;

    let mut hasher = Sha256::new();
    hasher.update(head.as_bytes());
    hasher.update(b"\n--DIFF--\n");
    hasher.update(diff.as_bytes());
    hasher.update(b"\n--UNTRACKED--\n");

    let mut untracked_list: Vec<&str> = untracked
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !is_ignored_artifact(l))
        .collect();
    untracked_list.sort();
    for rel in untracked_list {
        hasher.update(rel.as_bytes());
        hasher.update(b"\0");
        if let Ok(bytes) = fs::read(root.join(rel)) {
            hasher.update(&bytes);
        }
        hasher.update(b"\n");
    }
    Ok(hasher.finalize_hex())
}

/// Creates a snapshot commit object of the current working tree (excluding `.oa/`) without moving HEAD.
pub fn snapshot_working_tree(
    root: &Path,
    parent_ref: &str,
    target_ref: &str,
    message: &str,
) -> Result<String, String> {
    let oa_dir = root.join(".oa");
    fs::create_dir_all(&oa_dir).map_err(|e| format!("failed to create .oa dir: {e}"))?;
    let seq = INDEX_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_index = oa_dir.join(format!("tmp_index_{}_{}", std::process::id(), seq));
    let _ = fs::remove_file(&tmp_index);

    let parent_sha = git_cmd(root, &["rev-parse", parent_ref])?;

    let read_tree = Command::new("git")
        .args(["read-tree", &parent_sha])
        .current_dir(root)
        .env("GIT_INDEX_FILE", &tmp_index)
        .output()
        .map_err(|e| format!("git read-tree failed: {e}"))?;
    if !read_tree.status.success() {
        let _ = fs::remove_file(&tmp_index);
        return Err(format!(
            "git read-tree failed: {}",
            String::from_utf8_lossy(&read_tree.stderr)
        ));
    }

    let add = Command::new("git")
        .args(["add", "-A"])
        .current_dir(root)
        .env("GIT_INDEX_FILE", &tmp_index)
        .output()
        .map_err(|e| format!("git add failed: {e}"))?;
    if !add.status.success() {
        let _ = fs::remove_file(&tmp_index);
        return Err(format!(
            "git add failed: {}",
            String::from_utf8_lossy(&add.stderr)
        ));
    }

    let _ = Command::new("git")
        .args(["rm", "-rf", "--cached", "--ignore-unmatch", ".oa"])
        .current_dir(root)
        .env("GIT_INDEX_FILE", &tmp_index)
        .output();

    if let Ok(staged) = Command::new("git")
        .args(["-c", "core.quotepath=false", "ls-files"])
        .current_dir(root)
        .env("GIT_INDEX_FILE", &tmp_index)
        .output()
    {
        if staged.status.success() {
            let ignored: Vec<String> = String::from_utf8_lossy(&staged.stdout)
                .lines()
                .map(str::trim)
                .filter(|p| !p.is_empty() && is_ignored_artifact(p))
                .map(str::to_string)
                .collect();
            if !ignored.is_empty() {
                let mut rm_cmd = Command::new("git");
                rm_cmd
                    .args(["rm", "-rf", "--cached", "--ignore-unmatch", "--"])
                    .args(&ignored)
                    .current_dir(root)
                    .env("GIT_INDEX_FILE", &tmp_index);
                let _ = rm_cmd.output();
            }
        }
    }

    let write_tree = Command::new("git")
        .args(["write-tree"])
        .current_dir(root)
        .env("GIT_INDEX_FILE", &tmp_index)
        .output()
        .map_err(|e| format!("git write-tree failed: {e}"))?;
    let _ = fs::remove_file(&tmp_index);
    if !write_tree.status.success() {
        return Err(format!(
            "git write-tree failed: {}",
            String::from_utf8_lossy(&write_tree.stderr)
        ));
    }
    let tree_sha = String::from_utf8_lossy(&write_tree.stdout)
        .trim()
        .to_string();

    let commit_out = Command::new("git")
        .args(["commit-tree", &tree_sha, "-p", &parent_sha, "-m", message])
        .current_dir(root)
        .env("GIT_AUTHOR_NAME", "oa")
        .env("GIT_AUTHOR_EMAIL", "oa@localhost")
        .env("GIT_COMMITTER_NAME", "oa")
        .env("GIT_COMMITTER_EMAIL", "oa@localhost")
        .output()
        .map_err(|e| format!("git commit-tree failed: {e}"))?;
    if !commit_out.status.success() {
        return Err(format!(
            "git commit-tree failed: {}",
            String::from_utf8_lossy(&commit_out.stderr)
        ));
    }
    let commit_sha = String::from_utf8_lossy(&commit_out.stdout)
        .trim()
        .to_string();

    git_cmd(root, &["update-ref", target_ref, &commit_sha])?;
    Ok(commit_sha)
}

/// Ensures a detached shadow worktree exists at `worktree_path` checked out to `commit_sha`.
pub fn ensure_shadow_worktree(
    root: &Path,
    worktree_path: &Path,
    commit_sha: &str,
) -> Result<(), String> {
    let _ = git_cmd(root, &["worktree", "prune"]);
    if worktree_path.exists() {
        let checkout = Command::new("git")
            .args(["checkout", "--detach", "--force", commit_sha])
            .current_dir(worktree_path)
            .output();
        if matches!(checkout, Ok(o) if o.status.success()) {
            let _ = git_cmd(worktree_path, &["clean", "-fd"]);
            return Ok(());
        }
        let _ = git_cmd(
            root,
            &[
                "worktree",
                "remove",
                "--force",
                &worktree_path.to_string_lossy(),
            ],
        );
        let _ = fs::remove_dir_all(worktree_path);
        let _ = git_cmd(root, &["worktree", "prune"]);
    }

    if let Some(parent) = worktree_path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("failed to create worktree parent: {e}"))?;
    }
    git_cmd(
        root,
        &[
            "worktree",
            "add",
            "--detach",
            "--force",
            &worktree_path.to_string_lossy(),
            commit_sha,
        ],
    )?;
    Ok(())
}

fn is_oa_path(rel: &str) -> bool {
    rel == ".oa" || rel.starts_with(".oa/") || rel.starts_with(".oa\\")
}

fn join_git_rel(root: &Path, rel: &str) -> PathBuf {
    rel.split('/')
        .filter(|seg| !seg.is_empty())
        .fold(root.to_path_buf(), |p, seg| p.join(seg))
}

fn prune_empty_parents(root: &Path, removed_file: &Path) {
    let mut cur = removed_file.parent();
    while let Some(dir) = cur {
        if dir == root {
            break;
        }
        if let Ok(rel) = dir.strip_prefix(root) {
            if let Some(first) = rel.components().next() {
                let name = first.as_os_str();
                if name == ".oa" || name == ".git" {
                    break;
                }
            }
        } else {
            break;
        }
        if fs::remove_dir(dir).is_err() {
            break;
        }
        cur = dir.parent();
    }
}

/// Restores the main working tree (excluding `.oa/`) to match `target_ref`.
pub fn restore_working_tree_to_ref(root: &Path, target_ref: &str) -> Result<(), String> {
    let sha = git_cmd(root, &["rev-parse", target_ref])?;

    let target_files: std::collections::BTreeSet<String> =
        git_cmd(root, &["ls-tree", "-r", "--name-only", &sha])?
            .lines()
            .map(|l| l.trim_end_matches('\r'))
            .filter(|l| !l.is_empty())
            .map(str::to_string)
            .collect();

    // Unstage and remove tracked/staged files absent from `target_ref` (for example,
    // files deleted in `refs/oa/best` and recreated in a rejected experiment, or files
    // newly staged via `git add`).
    let indexed = git_cmd(root, &["ls-files"])?;
    let extra_indexed: Vec<String> = indexed
        .lines()
        .map(|l| l.trim_end_matches('\r'))
        .filter(|l| !l.is_empty() && !is_oa_path(l) && !target_files.contains(*l))
        .map(str::to_string)
        .collect();
    for chunk in extra_indexed.chunks(200) {
        let mut rm_cmd = Command::new("git");
        rm_cmd
            .args([
                "-c",
                "core.quotepath=false",
                "rm",
                "-f",
                "--cached",
                "--ignore-unmatch",
                "--",
            ])
            .args(chunk)
            .current_dir(root);
        let out = rm_cmd
            .output()
            .map_err(|e| format!("failed to run git rm --cached during restore: {e}"))?;
        if !out.status.success() {
            return Err(format!(
                "git rm --cached failed during restore: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        for rel in chunk {
            let abs = join_git_rel(root, rel);
            let _ = fs::remove_file(&abs);
            prune_empty_parents(root, &abs);
        }
    }

    // Remove untracked non-ignored files absent from `target_ref` and prune newly emptied dirs.
    let untracked = git_cmd(
        root,
        &[
            "ls-files",
            "--others",
            "--exclude-standard",
            "--",
            ".",
            ":!.oa",
        ],
    )?;
    for rel in untracked
        .lines()
        .map(|l| l.trim_end_matches('\r'))
        .filter(|l| !l.is_empty())
    {
        if !is_oa_path(rel) && !target_files.contains(rel) {
            let abs = join_git_rel(root, rel);
            let _ = fs::remove_file(&abs);
            prune_empty_parents(root, &abs);
        }
    }

    if !target_files.is_empty() {
        git_cmd(root, &["checkout", &sha, "--", "."])?;
    }
    Ok(())
}

pub fn update_ref(root: &Path, ref_name: &str, commit_sha: &str) -> Result<(), String> {
    git_cmd(root, &["update-ref", ref_name, commit_sha])?;
    Ok(())
}

pub fn list_tracked_files(root: &Path) -> Result<Vec<String>, String> {
    let out = git_cmd(root, &["ls-files"])?;
    Ok(out
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect())
}

pub fn diff_stat_refs(root: &Path, from_ref: &str, to_ref: &str) -> String {
    git_cmd(root, &["diff", "--stat", from_ref, to_ref]).unwrap_or_default()
}

pub fn diff_refs(root: &Path, from_ref: &str, to_ref: &str) -> Result<String, String> {
    let output = Command::new("git")
        .args(["-c", "core.quotepath=false", "diff", from_ref, to_ref])
        .current_dir(root)
        .output()
        .map_err(|e| format!("failed to run git diff {from_ref} {to_ref}: {e}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(format!("git diff {from_ref} {to_ref} failed: {stderr}"));
    }
    Ok(String::from_utf8_lossy(&output.stdout).to_string())
}

pub fn diff_name_only_refs(root: &Path, from_ref: &str, to_ref: &str) -> Vec<String> {
    git_cmd(root, &["diff", "--name-only", from_ref, to_ref])
        .unwrap_or_default()
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !is_ignored_artifact(l))
        .map(str::to_string)
        .collect()
}

pub fn remove_shadow_worktree(root: &Path, worktree_path: &Path) -> bool {
    if !worktree_path.exists() {
        return false;
    }
    let _ = git_cmd(
        root,
        &[
            "worktree",
            "remove",
            "--force",
            &worktree_path.to_string_lossy(),
        ],
    );
    if worktree_path.exists() {
        let _ = fs::remove_dir_all(worktree_path);
    }
    let _ = git_cmd(root, &["worktree", "prune"]);
    true
}

pub fn delete_oa_refs(root: &Path) -> Result<Vec<String>, String> {
    let raw = git_cmd(root, &["for-each-ref", "--format=%(refname)", "refs/oa/"])?;
    let mut deleted = Vec::new();
    for r in raw.lines().map(str::trim).filter(|l| !l.is_empty()) {
        git_cmd(root, &["update-ref", "-d", r])?;
        deleted.push(r.to_string());
    }
    Ok(deleted)
}

/// Ensures `.oa/` is excluded via `.git/info/exclude` without dirtying tracked `.gitignore`.
pub fn ensure_oa_git_excluded(root: &Path) -> Result<(), String> {
    let rel = git_cmd(root, &["rev-parse", "--git-path", "info/exclude"])?;
    let exclude_path = if Path::new(&rel).is_absolute() {
        PathBuf::from(rel)
    } else {
        root.join(rel)
    };
    if let Some(parent) = exclude_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let existing = fs::read_to_string(&exclude_path).unwrap_or_default();
    if existing
        .lines()
        .any(|line| line.trim() == ".oa/" || line.trim() == ".oa")
    {
        return Ok(());
    }
    let mut updated = existing;
    if !updated.is_empty() && !updated.ends_with('\n') {
        updated.push('\n');
    }
    updated.push_str(".oa/\n");
    fs::write(&exclude_path, updated)
        .map_err(|e| format!("failed to update {}: {e}", exclude_path.display()))?;
    Ok(())
}

/// Basic metadata for a single git commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitMeta {
    pub sha: String,
    pub short_sha: String,
    pub author: String,
    pub date: String,
    pub subject: String,
}

/// Returns `true` if `ancestor` is an ancestor of (or equal to) `descendant`.
pub fn is_ancestor(root: &Path, ancestor: &str, descendant: &str) -> Result<bool, String> {
    let output = Command::new("git")
        .args([
            "-c",
            "core.quotepath=false",
            "merge-base",
            "--is-ancestor",
            ancestor,
            descendant,
        ])
        .current_dir(root)
        .output()
        .map_err(|e| format!("failed to run git merge-base --is-ancestor: {e}"))?;
    match output.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
            Err(format!("git merge-base --is-ancestor failed: {stderr}"))
        }
    }
}

/// Lists commits in `good_sha..bad_sha` ordered oldest-to-newest using `--first-parent`,
/// falling back to `--ancestry-path` if `good_sha` is only reachable via a merged parent.
pub fn commit_range_first_parent(
    root: &Path,
    good_sha: &str,
    bad_sha: &str,
) -> Result<Vec<String>, String> {
    if good_sha == bad_sha {
        return Err(format!(
            "--good and --bad resolve to the same commit ({good_sha}); commit range is empty"
        ));
    }
    if !is_ancestor(root, good_sha, bad_sha)? {
        return Err(format!(
            "--good commit '{good_sha}' is not an ancestor of --bad commit '{bad_sha}'"
        ));
    }
    let range = format!("{good_sha}..{bad_sha}");
    let first_parent = git_cmd(root, &["rev-list", "--first-parent", "--reverse", &range])?;
    let mut commits: Vec<String> = first_parent
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect();
    if commits.is_empty() {
        let ancestry = git_cmd(root, &["rev-list", "--ancestry-path", "--reverse", &range])?;
        commits = ancestry
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(str::to_string)
            .collect();
    }
    if commits.is_empty() {
        return Err(format!("commit range '{range}' is empty"));
    }
    Ok(commits)
}

/// Reads SHA, short SHA, author, ISO committer date, and subject for a commit.
pub fn commit_metadata(root: &Path, rev: &str) -> Result<CommitMeta, String> {
    let raw = git_cmd(
        root,
        &["show", "-s", "--format=%H%n%h%n%an <%ae>%n%cI%n%s", rev],
    )?;
    let mut lines = raw.lines();
    let sha = lines.next().unwrap_or(rev).trim().to_string();
    let short_sha = lines
        .next()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| sha.chars().take(8).collect());
    let author = lines.next().unwrap_or("").trim().to_string();
    let date = lines.next().unwrap_or("").trim().to_string();
    let subject = lines.next().unwrap_or("").trim().to_string();
    Ok(CommitMeta {
        sha,
        short_sha,
        author,
        date,
        subject,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempGitRepo {
        path: PathBuf,
    }

    impl TempGitRepo {
        fn new(label: &str) -> Self {
            let seq = INDEX_SEQ.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "oa_git_test_{label}_{}_{}",
                std::process::id(),
                seq
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).expect("create temp git repo");
            let repo = Self { path };
            repo.git(&["init"]);
            repo.git(&["config", "user.name", "OA Test"]);
            repo.git(&["config", "user.email", "oa-test@example.com"]);
            repo.git(&["config", "core.autocrlf", "false"]);
            repo
        }

        fn git(&self, args: &[&str]) -> String {
            git_cmd(&self.path, args).expect("git command should succeed")
        }

        fn write(&self, rel: &str, content: &str) {
            let p = join_git_rel(&self.path, rel);
            if let Some(parent) = p.parent() {
                fs::create_dir_all(parent).expect("create parent dirs");
            }
            fs::write(&p, content).expect("write file");
        }
    }

    impl Drop for TempGitRepo {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    #[test]
    fn restore_working_tree_handles_deleted_in_best_staged_nested_dirs_unicode_and_oa() {
        let repo = TempGitRepo::new("restore_hardened");
        repo.write("keep.txt", "v1\n");
        repo.write("obsolete.txt", "remove me in best\n");
        repo.write("данные/файл.txt", "unicode v1\n");
        repo.git(&["add", "."]);
        repo.git(&["commit", "-m", "initial"]);

        ensure_oa_git_excluded(&repo.path).expect("exclude .oa");
        repo.write(".oa/config.json", "{\"ok\":true}\n");
        repo.write(".oa/sub/ledger.jsonl", "{\"id\":1}\n");

        // Verify core.quotepath=false returns unescaped UTF-8 paths.
        let tracked = list_tracked_files(&repo.path).expect("list tracked");
        assert!(
            tracked.iter().any(|f| f == "данные/файл.txt"),
            "expected unescaped Unicode filename in {tracked:?}"
        );

        // Simulate a kept iteration that updates keep.txt + Unicode file and deletes obsolete.txt.
        repo.write("keep.txt", "v2-best\n");
        repo.write("данные/файл.txt", "unicode v2-best\n");
        fs::remove_file(repo.path.join("obsolete.txt")).expect("delete obsolete.txt");
        let best_sha = snapshot_working_tree(&repo.path, "HEAD", "refs/oa/best", "best snapshot")
            .expect("snapshot best");
        assert!(!best_sha.is_empty());

        // Simulate a rejected experiment that:
        // 1. Modifies keep.txt and Unicode file
        // 2. Recreates obsolete.txt (deleted in refs/oa/best, still present in HEAD)
        // 3. Creates and stages a brand-new file inside a nested directory
        // 4. Creates nested untracked files (including a Unicode filename)
        repo.write("keep.txt", "v3-broken\n");
        repo.write("данные/файл.txt", "unicode v3-broken\n");
        repo.write("obsolete.txt", "recreated by rejected experiment\n");
        repo.write("staged_dir/sub/added.txt", "staged content\n");
        repo.git(&["add", "staged_dir/sub/added.txt"]);
        repo.write("scratch/deep/nested/temp.txt", "untracked content\n");
        repo.write("данные/черновик/tmp.txt", "untracked unicode\n");

        let changed_before = changed_files_vs_ref(&repo.path, "refs/oa/best").expect("changed");
        assert!(changed_before
            .iter()
            .any(|f| f == "данные/черновик/tmp.txt"));
        assert!(changed_before
            .iter()
            .any(|f| f == "staged_dir/sub/added.txt"));

        // Roll back to refs/oa/best.
        restore_working_tree_to_ref(&repo.path, "refs/oa/best").expect("restore to best");

        // Kept contents are restored accurately (including Unicode file).
        assert_eq!(
            fs::read_to_string(repo.path.join("keep.txt"))
                .unwrap()
                .replace("\r\n", "\n"),
            "v2-best\n"
        );
        assert_eq!(
            fs::read_to_string(join_git_rel(&repo.path, "данные/файл.txt"))
                .unwrap()
                .replace("\r\n", "\n"),
            "unicode v2-best\n"
        );

        // Deleted-in-best file is removed from both disk and index.
        assert!(!repo.path.join("obsolete.txt").exists());

        // Newly staged file is unstaged and deleted, and its empty parent dirs are pruned.
        assert!(!join_git_rel(&repo.path, "staged_dir/sub/added.txt").exists());
        assert!(!repo.path.join("staged_dir").exists());

        // Nested untracked dirs are completely pruned.
        assert!(!repo.path.join("scratch").exists());
        assert!(!join_git_rel(&repo.path, "данные/черновик").exists());
        // Sibling tracked Unicode file keeps its parent directory intact.
        assert!(join_git_rel(&repo.path, "данные/файл.txt").is_file());

        // No residual diff vs refs/oa/best.
        let changed_after = changed_files_vs_ref(&repo.path, "refs/oa/best").expect("changed");
        assert!(
            changed_after.is_empty(),
            "expected zero diff vs refs/oa/best, got {changed_after:?}"
        );

        // .oa/ state must remain completely untouched.
        assert_eq!(
            fs::read_to_string(repo.path.join(".oa").join("config.json")).unwrap(),
            "{\"ok\":true}\n"
        );
        assert_eq!(
            fs::read_to_string(repo.path.join(".oa").join("sub").join("ledger.jsonl")).unwrap(),
            "{\"id\":1}\n"
        );
    }

    #[test]
    fn commit_range_first_parent_and_metadata_resolve_ordered_commits_and_reject_invalid() {
        let repo = TempGitRepo::new("bisect_range");
        let mut shas = Vec::new();
        for idx in 1..=4 {
            repo.write("f.txt", &format!("v{idx}\n"));
            repo.git(&["add", "f.txt"]);
            repo.git(&["commit", "-m", &format!("commit #{idx}")]);
            shas.push(head_sha(&repo.path).expect("head sha"));
        }

        assert!(is_ancestor(&repo.path, &shas[0], &shas[3]).unwrap());
        assert!(!is_ancestor(&repo.path, &shas[3], &shas[0]).unwrap());

        let range = commit_range_first_parent(&repo.path, &shas[0], &shas[3]).unwrap();
        assert_eq!(
            range,
            vec![shas[1].clone(), shas[2].clone(), shas[3].clone()]
        );

        let meta = commit_metadata(&repo.path, &shas[2]).unwrap();
        assert_eq!(meta.sha, shas[2]);
        assert!(!meta.short_sha.is_empty());
        assert_eq!(meta.author, "OA Test <oa-test@example.com>");
        assert_eq!(meta.subject, "commit #3");

        // Reversed range and identical commit must error cleanly.
        assert!(commit_range_first_parent(&repo.path, &shas[3], &shas[0])
            .unwrap_err()
            .contains("not an ancestor"));
        assert!(commit_range_first_parent(&repo.path, &shas[1], &shas[1])
            .unwrap_err()
            .contains("same commit"));
    }
}
