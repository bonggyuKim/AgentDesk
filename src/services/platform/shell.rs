//! Platform-aware shell command execution.
//!
//! Abstracts `bash -c` (Unix) vs `cmd /C` (Windows) behind a unified API.

use std::process::Command;

#[allow(unused_imports)]
pub(crate) use crate::services::git::{
    ManagedWorktreeCleanup, cleanup_managed_worktree, ensure_worktree_for_issue,
    find_latest_commit_for_issue, find_worktree_for_issue, git_best_commit_for_dispatch,
    git_branch_containing_commit, git_branch_name, git_dispatch_baseline_commit, git_head_commit,
    git_latest_commit_for_issue, git_mainline_commit_for_issue_since, git_mainline_head_commit,
    git_mainline_issue_numbers, git_merge_base, git_tracked_change_paths,
    git_tracked_change_paths_strict, is_mainlike_branch, is_no_repo_mapping_error,
    parse_github_repo_from_remote, resolve_repo_dir, resolve_repo_dir_for_id,
    resolve_repo_dir_for_target,
};

/// Build a `Command` for the platform shell, ready for further customization.
///
/// Returns a `Command` set up as `bash -c <cmd>` (Unix) or `cmd.exe /C <cmd>` (Windows).
/// Caller can add `.stdin()`, `.stdout()`, `.current_dir()`, etc.
pub fn shell_command_builder(cmd: &str) -> Command {
    #[cfg(unix)]
    {
        let mut c = Command::new("bash");
        c.args(["-c", cmd]);
        c
    }
    #[cfg(windows)]
    {
        let mut c = Command::new("cmd.exe");
        c.args(["/C", cmd]);
        c
    }
}

/// Get the short hostname of the current machine.
///
/// Resolved once per process and cached: this is called from session-key
/// construction, node registry bootstrap and metrics, so spawning `hostname`
/// on every call is pure overhead.
///
/// Platform note: Windows `hostname.exe` rejects `-s` (it prints usage to
/// stderr and leaves stdout empty), so the old unconditional `hostname -s`
/// resolved to an empty string there. An empty host silently corrupts every
/// `<provider>/<token>/<host>:<tmux>` session key built from it, which in turn
/// makes the session-key parser reject the key and leaves sessions unkillable.
/// `COMPUTERNAME` is therefore the primary source on Windows, and any empty or
/// non-zero-exit lookup falls back to "localhost" instead of an empty name.
pub fn hostname_short() -> String {
    static CACHED: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    CACHED.get_or_init(resolve_hostname_short).clone()
}

fn resolve_hostname_short() -> String {
    #[cfg(windows)]
    let sources: [(&str, Option<String>); 3] = [
        ("env:COMPUTERNAME", hostname_from_env("COMPUTERNAME")),
        ("cmd:hostname", hostname_from_command(&[])),
        ("env:HOSTNAME", hostname_from_env("HOSTNAME")),
    ];
    #[cfg(not(windows))]
    let sources: [(&str, Option<String>); 3] = [
        ("cmd:hostname -s", hostname_from_command(&["-s"])),
        ("cmd:hostname", hostname_from_command(&[])),
        ("env:HOSTNAME", hostname_from_env("HOSTNAME")),
    ];

    for (source, value) in sources {
        if let Some(name) = value {
            tracing::info!(
                target: "platform",
                "[hostname] resolved short_hostname={name} source={source}"
            );
            return name;
        }
    }

    tracing::warn!(
        target: "platform",
        "[hostname] short-hostname lookup failed on every source; falling back to localhost"
    );
    "localhost".to_string()
}

/// Run `hostname [args]` and return its short name, or `None` when the process
/// fails to spawn, exits non-zero, or writes nothing usable to stdout.
fn hostname_from_command(args: &[&str]) -> Option<String> {
    let output = Command::new("hostname").args(args).output().ok()?;
    if !output.status.success() {
        return None;
    }
    normalize_hostname(&String::from_utf8_lossy(&output.stdout))
}

fn hostname_from_env(key: &str) -> Option<String> {
    normalize_hostname(&std::env::var(key).ok()?)
}

/// Trim surrounding whitespace, keep only the first line, and drop any DNS
/// suffix so callers always get a short name. Empty results become `None`.
fn normalize_hostname(raw: &str) -> Option<String> {
    let short = raw
        .lines()
        .next()
        .unwrap_or_default()
        .trim()
        .split('.')
        .next()
        .unwrap_or_default()
        .trim();
    (!short.is_empty()).then(|| short.to_string())
}

#[cfg(test)]
mod tests {
    use super::{hostname_short, normalize_hostname};

    #[test]
    fn normalize_hostname_strips_dns_suffix_and_trailing_newline() {
        assert_eq!(
            normalize_hostname("mac-mini.local\n").as_deref(),
            Some("mac-mini")
        );
        assert_eq!(
            normalize_hostname("  DESKTOP-E0NLE98  ").as_deref(),
            Some("DESKTOP-E0NLE98")
        );
    }

    #[test]
    fn normalize_hostname_rejects_empty_output() {
        // Windows `hostname -s` writes its usage text to stderr and leaves
        // stdout empty; that must not become an empty host segment.
        assert_eq!(normalize_hostname(""), None);
        assert_eq!(normalize_hostname("   \n"), None);
    }

    #[test]
    fn hostname_short_is_never_empty() {
        let name = hostname_short();
        assert!(!name.trim().is_empty());
        assert!(!name.contains(':'));
        assert!(!name.contains('/'));
    }
}
