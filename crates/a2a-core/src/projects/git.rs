//! Bounded Git invocations used for project validation and worktree lifecycle.
//!
//! Every call runs under a finite timeout that bounds the whole operation, not
//! just the Git process. The child is spawned in its own process group, its two
//! pipes are drained on separate threads so a large output cannot stall it, and
//! the output is collected under the same deadline. If the process overruns, or
//! a descendant keeps a pipe open past the deadline, the entire process group is
//! killed so the call always returns within its budget. These calls block, so
//! callers run them off the async workers. Commands are local and offline.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use super::model::ProjectError;

/// Default budget for a single Git command. Local worktree and ref operations
/// complete well within this; an overrun is treated as a failure.
pub const DEFAULT_GIT_TIMEOUT: Duration = Duration::from_secs(20);

/// Poll interval while waiting for a child to exit.
const POLL_INTERVAL: Duration = Duration::from_millis(25);

/// Outcome of a finished command.
struct GitOutput {
    success: bool,
    stdout: String,
    stderr: String,
}

/// Spawn a command in its own process group with piped output, so the whole
/// subtree (the process and any descendant it starts, such as a hook) can be
/// signalled together. Returns the child and, on Unix, its process-group id.
fn spawn_grouped(cmd: &mut Command) -> std::io::Result<(Child, Option<i32>)> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // A new process group rooted at the child, so a later group kill reaches
        // its descendants without touching the daemon's own processes.
        cmd.process_group(0);
    }
    let child = cmd.spawn()?;
    #[cfg(unix)]
    let pgid = Some(child.id() as i32);
    #[cfg(not(unix))]
    let pgid = None;
    Ok((child, pgid))
}

/// Kill the whole process group (and reap the direct child), releasing any
/// descendant that still holds a pipe. Bounded: it signals and returns.
fn abort(child: &mut Child, pgid: Option<i32>) {
    #[cfg(unix)]
    if let Some(pgid) = pgid {
        // Negative pid signals every process in the group.
        unsafe {
            libc::kill(-pgid, libc::SIGKILL);
        }
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// Receive a reader's buffer, but no later than `deadline`.
fn recv_before(rx: &mpsc::Receiver<Vec<u8>>, deadline: Instant) -> Option<Vec<u8>> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    rx.recv_timeout(remaining).ok()
}

/// Wait for `child` and collect its output, bounded by `timeout` end to end.
///
/// Both pipes are drained on their own threads, so a large output never fills a
/// pipe and stalls the child. The deadline covers the process wait and the
/// output collection together: if the process overruns, or a descendant keeps a
/// pipe open past the deadline, the process group is killed and the call is
/// reported as a timeout rather than waiting on the descendant.
fn collect(
    mut child: Child,
    pgid: Option<i32>,
    label: String,
    timeout: Duration,
) -> Result<GitOutput, ProjectError> {
    let deadline = Instant::now() + timeout;
    let mut out_pipe = child.stdout.take();
    let mut err_pipe = child.stderr.take();
    let (out_tx, out_rx) = mpsc::channel::<Vec<u8>>();
    let (err_tx, err_rx) = mpsc::channel::<Vec<u8>>();
    thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(ref mut pipe) = out_pipe {
            let _ = pipe.read_to_end(&mut buf);
        }
        let _ = out_tx.send(buf);
    });
    thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(ref mut pipe) = err_pipe {
            let _ = pipe.read_to_end(&mut buf);
        }
        let _ = err_tx.send(buf);
    });

    // Wait for the process to exit, bounded by the deadline.
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {
                if Instant::now() >= deadline {
                    break None;
                }
                thread::sleep(POLL_INTERVAL);
            }
            Err(e) => {
                abort(&mut child, pgid);
                return Err(ProjectError::Git(format!(
                    "failed to wait for {label}: {e}"
                )));
            }
        }
    };

    // Collect both pipes under the same overall deadline.
    let stdout = recv_before(&out_rx, deadline);
    let stderr = recv_before(&err_rx, deadline);

    match (status, stdout, stderr) {
        (Some(status), Some(out), Some(err)) => Ok(GitOutput {
            success: status.success(),
            stdout: String::from_utf8_lossy(&out).into_owned(),
            stderr: String::from_utf8_lossy(&err).into_owned(),
        }),
        _ => {
            abort(&mut child, pgid);
            Err(ProjectError::Git(format!(
                "{label} timed out after {timeout:?}"
            )))
        }
    }
}

/// Run `git` in `repo` with `args`, bounded by `timeout`.
fn run_git(repo: &Path, args: &[&str], timeout: Duration) -> Result<GitOutput, ProjectError> {
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(repo).args(args);
    let (child, pgid) = spawn_grouped(&mut cmd)
        .map_err(|e| ProjectError::Git(format!("failed to spawn git: {e}")))?;
    collect(child, pgid, format!("git {}", args.join(" ")), timeout)
}

/// Whether `path` is the working tree of a Git repository.
pub fn is_git_repository(path: &Path, timeout: Duration) -> bool {
    match run_git(path, &["rev-parse", "--is-inside-work-tree"], timeout) {
        Ok(out) => out.success && out.stdout.trim() == "true",
        Err(_) => false,
    }
}

/// Whether a local branch exists in `repo`.
pub fn branch_exists(repo: &Path, branch: &str, timeout: Duration) -> bool {
    let refname = format!("refs/heads/{branch}");
    match run_git(
        repo,
        &["show-ref", "--verify", "--quiet", &refname],
        timeout,
    ) {
        Ok(out) => out.success,
        Err(_) => false,
    }
}

/// The repository's current branch, used when an import omits the base branch.
pub fn current_branch(repo: &Path, timeout: Duration) -> Option<String> {
    let out = run_git(repo, &["rev-parse", "--abbrev-ref", "HEAD"], timeout).ok()?;
    if !out.success {
        return None;
    }
    let branch = out.stdout.trim().to_string();
    if branch.is_empty() || branch == "HEAD" {
        None
    } else {
        Some(branch)
    }
}

/// Create a worktree at `path` detached at `commit`.
///
/// The caller passes an exact commit, not a branch name, so the checkout lands
/// on the commit that was recorded as its base even if the branch advances
/// between resolving it and this call. A detached checkout also avoids claiming
/// a branch, so a worktree can be based on a branch already checked out in the
/// primary working tree, and its removal leaves no branch behind.
pub fn add_worktree(
    repo: &Path,
    path: &Path,
    commit: &str,
    timeout: Duration,
) -> Result<(), ProjectError> {
    let path_str = path.to_string_lossy();
    let out = run_git(
        repo,
        &["worktree", "add", "--detach", &path_str, commit],
        timeout,
    )?;
    if out.success {
        Ok(())
    } else {
        Err(ProjectError::Git(format!(
            "git worktree add failed: {}",
            out.stderr.trim()
        )))
    }
}

/// Remove the worktree registered at `path`. Never forced, so a worktree with
/// local changes is refused by Git and preserved.
pub fn remove_worktree(repo: &Path, path: &Path, timeout: Duration) -> Result<(), ProjectError> {
    let path_str = path.to_string_lossy();
    let out = run_git(repo, &["worktree", "remove", &path_str], timeout)?;
    if out.success {
        Ok(())
    } else {
        Err(ProjectError::Git(format!(
            "git worktree remove failed: {}",
            out.stderr.trim()
        )))
    }
}

/// Whether a worktree is registered at `path` in `repo`.
///
/// Returns `Err` when the registration cannot be determined (Git failed), so a
/// caller never mistakes an uncertain state for a confirmed absence. The match
/// does not require the directory to exist, so a moved or deleted checkout that
/// Git still lists (a prunable entry) is reported as registered.
pub fn worktree_registered(
    repo: &Path,
    path: &Path,
    timeout: Duration,
) -> Result<bool, ProjectError> {
    let out = run_git(repo, &["worktree", "list", "--porcelain"], timeout)?;
    if !out.success {
        return Err(ProjectError::Git(format!(
            "git worktree list failed: {}",
            out.stderr.trim()
        )));
    }
    let target = normalize(path);
    Ok(out
        .stdout
        .lines()
        .filter_map(|line| line.strip_prefix("worktree "))
        .any(|listed| normalize(Path::new(listed)) == target))
}

/// Whether the working tree at `path` has uncommitted or ignored local content.
///
/// Returns `Err` when status cannot be read, so a caller preserves the worktree
/// rather than removing it on uncertainty.
pub fn worktree_is_dirty(path: &Path, timeout: Duration) -> Result<bool, ProjectError> {
    let out = run_git(path, &["status", "--porcelain", "--ignored"], timeout)?;
    if !out.success {
        return Err(ProjectError::Git(format!(
            "git status failed: {}",
            out.stderr.trim()
        )));
    }
    Ok(!out.stdout.trim().is_empty())
}

/// Resolve a revision to its commit id, or `None` when it does not resolve.
/// Used to confirm a worktree's recorded base still exists.
pub fn resolve_commit(
    repo: &Path,
    rev: &str,
    timeout: Duration,
) -> Result<Option<String>, ProjectError> {
    let spec = format!("{rev}^{{commit}}");
    let out = run_git(repo, &["rev-parse", "--verify", "--quiet", &spec], timeout)?;
    if !out.success {
        return Ok(None);
    }
    let sha = out.stdout.trim().to_string();
    Ok((!sha.is_empty()).then_some(sha))
}

/// Whether `ancestor` is an ancestor of (or equal to) `descendant`, evaluated in
/// `cwd`. Used to confirm a worktree's checkout descends from its recorded base.
pub fn is_ancestor(
    cwd: &Path,
    ancestor: &str,
    descendant: &str,
    timeout: Duration,
) -> Result<bool, ProjectError> {
    let out = run_git(
        cwd,
        &["merge-base", "--is-ancestor", ancestor, descendant],
        timeout,
    )?;
    Ok(out.success)
}

/// Resolve a path to a stable comparison form: its canonical path when it
/// exists, otherwise the path as given. Git records absolute worktree paths, so
/// an absent one still compares equal to the same absent path.
fn normalize(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

#[cfg(test)]
pub(crate) mod test_support {
    use super::*;

    /// Initialize a throwaway Git repository with one commit on `main`.
    pub fn init_repo(dir: &Path) {
        let timeout = DEFAULT_GIT_TIMEOUT;
        std::fs::create_dir_all(dir).unwrap();
        run_git(dir, &["init", "-q", "-b", "main"], timeout).unwrap();
        run_git(dir, &["config", "user.email", "test@example.com"], timeout).unwrap();
        run_git(dir, &["config", "user.name", "Test"], timeout).unwrap();
        std::fs::write(dir.join("README.md"), b"seed\n").unwrap();
        run_git(dir, &["add", "."], timeout).unwrap();
        run_git(dir, &["commit", "-q", "-m", "seed"], timeout).unwrap();
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::init_repo;
    use super::*;

    fn scratch() -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("a2a-git-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Run a non-git program through the same bounded collector, for timeout,
    /// large-output and descendant coverage that does not depend on git.
    fn run_program(
        program: &str,
        args: &[&str],
        timeout: Duration,
    ) -> Result<GitOutput, ProjectError> {
        let mut cmd = Command::new(program);
        cmd.args(args);
        let (child, pgid) =
            spawn_grouped(&mut cmd).map_err(|e| ProjectError::Git(format!("spawn failed: {e}")))?;
        collect(child, pgid, program.to_string(), timeout)
    }

    #[test]
    fn recognizes_a_git_repository_and_its_branch() {
        let base = scratch();
        let repo = base.join("repo");
        init_repo(&repo);
        assert!(is_git_repository(&repo, DEFAULT_GIT_TIMEOUT));
        assert!(branch_exists(&repo, "main", DEFAULT_GIT_TIMEOUT));
        assert!(!branch_exists(&repo, "nope", DEFAULT_GIT_TIMEOUT));
        std::fs::remove_dir_all(&base).ok();
    }

    #[test]
    fn rejects_a_non_repository_path() {
        let base = scratch();
        assert!(!is_git_repository(&base, DEFAULT_GIT_TIMEOUT));
        std::fs::remove_dir_all(&base).ok();
    }

    #[test]
    fn add_then_remove_worktree_round_trips() {
        let base = scratch();
        let repo = base.join("repo");
        init_repo(&repo);
        let wt = base.join("wt");
        add_worktree(&repo, &wt, "main", DEFAULT_GIT_TIMEOUT).unwrap();
        assert!(wt.exists());
        assert!(worktree_registered(&repo, &wt, DEFAULT_GIT_TIMEOUT).unwrap());
        remove_worktree(&repo, &wt, DEFAULT_GIT_TIMEOUT).unwrap();
        assert!(!wt.exists());
        assert!(!worktree_registered(&repo, &wt, DEFAULT_GIT_TIMEOUT).unwrap());
        std::fs::remove_dir_all(&base).ok();
    }

    #[test]
    fn a_moved_checkout_is_still_reported_as_registered() {
        let base = scratch();
        let repo = base.join("repo");
        init_repo(&repo);
        let wt = base.join("wt");
        add_worktree(&repo, &wt, "main", DEFAULT_GIT_TIMEOUT).unwrap();
        // Move the checkout away: Git still lists the original path.
        std::fs::rename(&wt, base.join("moved")).unwrap();
        assert!(
            worktree_registered(&repo, &wt, DEFAULT_GIT_TIMEOUT).unwrap(),
            "a moved checkout Git still lists must not read as absent"
        );
        // A targeted removal clears the moved entry, without a repo-wide prune.
        remove_worktree(&repo, &wt, DEFAULT_GIT_TIMEOUT).unwrap();
        assert!(!worktree_registered(&repo, &wt, DEFAULT_GIT_TIMEOUT).unwrap());
        std::fs::remove_dir_all(&base).ok();
    }

    #[test]
    fn add_worktree_pins_the_exact_commit_even_after_the_branch_moves() {
        let base = scratch();
        let repo = base.join("repo");
        init_repo(&repo);
        let c0 = resolve_commit(&repo, "main", DEFAULT_GIT_TIMEOUT)
            .unwrap()
            .unwrap();
        // The branch advances after the base commit was captured.
        run_git(
            &repo,
            &["commit", "-q", "--allow-empty", "-m", "advance"],
            DEFAULT_GIT_TIMEOUT,
        )
        .unwrap();
        let c1 = resolve_commit(&repo, "main", DEFAULT_GIT_TIMEOUT)
            .unwrap()
            .unwrap();
        assert_ne!(c0, c1, "the branch must have moved");

        // Creating from the captured commit checks out that commit, not the new
        // branch tip.
        let wt = base.join("wt");
        add_worktree(&repo, &wt, &c0, DEFAULT_GIT_TIMEOUT).unwrap();
        let head = resolve_commit(&wt, "HEAD", DEFAULT_GIT_TIMEOUT)
            .unwrap()
            .unwrap();
        assert_eq!(head, c0, "the checkout must sit at the recorded commit");
        assert_ne!(head, c1, "the checkout must not follow the moved branch");
        std::fs::remove_dir_all(&base).ok();
    }

    #[test]
    fn a_dirty_worktree_is_detected() {
        let base = scratch();
        let repo = base.join("repo");
        init_repo(&repo);
        let wt = base.join("wt");
        add_worktree(&repo, &wt, "main", DEFAULT_GIT_TIMEOUT).unwrap();
        assert!(!worktree_is_dirty(&wt, DEFAULT_GIT_TIMEOUT).unwrap());
        std::fs::write(wt.join("local.txt"), b"x\n").unwrap();
        assert!(worktree_is_dirty(&wt, DEFAULT_GIT_TIMEOUT).unwrap());
        std::fs::remove_dir_all(&base).ok();
    }

    #[test]
    fn a_command_that_overruns_is_killed_and_bounded() {
        let start = Instant::now();
        let result = run_program("sleep", &["30"], Duration::from_millis(500));
        let elapsed = start.elapsed();
        assert!(result.is_err(), "an overrun must be reported as an error");
        assert!(
            elapsed < Duration::from_secs(5),
            "the call must return near the deadline, not after the command, took {elapsed:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_descendant_holding_a_pipe_does_not_extend_the_deadline() {
        // The program exits at once but leaves a background descendant that keeps
        // the stdout pipe open well past the deadline. The call must still return
        // near the deadline, not when the descendant finally exits.
        let start = Instant::now();
        let result = run_program(
            "sh",
            &["-c", "sleep 30 & echo started"],
            Duration::from_millis(600),
        );
        let elapsed = start.elapsed();
        assert!(
            result.is_err(),
            "a descendant holding the pipe past the deadline is a timeout"
        );
        assert!(
            elapsed < Duration::from_secs(5),
            "the call must return near the deadline, not after the descendant, took {elapsed:?}"
        );
    }

    #[test]
    fn a_large_output_is_collected_without_deadlock() {
        // ~180 KiB on stdout, well past a pipe buffer: draining on a thread keeps
        // the child from blocking, so the collection completes.
        let result = run_program(
            "sh",
            &["-c", "yes abcdefghabcdefgh | head -n 20000"],
            Duration::from_secs(10),
        )
        .unwrap();
        assert!(result.success);
        assert_eq!(result.stdout.lines().count(), 20000);
    }
}
