//! `install-hook`: offer a git hook that runs quota-guard on what a commit or a
//! push changes. This repo offers the hook; a consuming repo decides to use it.
//!
//! Safe by default — it refuses to overwrite a hook that is not ours, and it
//! steps aside when the repo keeps its hooks under `core.hooksPath` (a versioned
//! folder, not ours to write in), printing the one line to add there by hand.

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use clap::Args;

const MARKER: &str = "sfcc-quota-guard";

#[derive(Args)]
pub struct InstallHookArgs {
    /// Install a pre-push hook (checks the commits since origin/main) instead of pre-commit.
    #[arg(long)]
    pre_push: bool,
    /// Replace an existing hook even when it is not ours.
    #[arg(long)]
    force: bool,
}

pub fn install(args: &InstallHookArgs) -> ExitCode {
    match write_hook(args) {
        Ok(hook) => {
            println!(
                "installed {} — runs: {}",
                hook.display(),
                command(args.pre_push)
            );
            ExitCode::SUCCESS
        }
        Err(message) => {
            eprintln!("{message}");
            ExitCode::FAILURE
        }
    }
}

fn write_hook(args: &InstallHookArgs) -> Result<PathBuf, String> {
    let here = std::env::current_dir().map_err(|error| error.to_string())?;
    let name = if args.pre_push {
        "pre-push"
    } else {
        "pre-commit"
    };

    if let Some(elsewhere) = hooks_path(&here) {
        return Err(format!(
            "git runs hooks from {elsewhere} (core.hooksPath), not .git/hooks — add this line to {elsewhere}/{name} yourself:\n  {}",
            command(args.pre_push)
        ));
    }

    let hooks = hooks_dir(&here).ok_or("no git repository found from here")?;
    std::fs::create_dir_all(&hooks)
        .map_err(|error| format!("cannot create {}: {error}", hooks.display()))?;

    let hook = hooks.join(name);
    if hook.exists() && !args.force {
        let existing = std::fs::read_to_string(&hook).unwrap_or_default();
        if !existing.contains(MARKER) {
            return Err(format!(
                "{} already exists and is not ours — re-run with --force to replace it, or add this line to it yourself:\n  {}",
                hook.display(),
                command(args.pre_push)
            ));
        }
    }

    std::fs::write(&hook, body(args.pre_push))
        .map_err(|error| format!("cannot write {}: {error}", hook.display()))?;
    make_executable(&hook);
    Ok(hook)
}

/// The command the hook runs. A pre-push check needs a ref to diff against;
/// pre-commit reads the working tree.
fn command(pre_push: bool) -> &'static str {
    if pre_push {
        "sfcc-quota-guard --since origin/main --fail-on high"
    } else {
        "sfcc-quota-guard --changed-only --fail-on high"
    }
}

/// Step aside when the tool is not on PATH, so a checkout without it can still
/// commit; otherwise quota-guard's own exit code fails the commit or push.
fn body(pre_push: bool) -> String {
    format!(
        "#!/bin/sh\n# {MARKER}: fail when a change blows an SFCC quota\ncommand -v sfcc-quota-guard >/dev/null 2>&1 || exit 0\n{}\n",
        command(pre_push)
    )
}

fn hooks_path(inside: &Path) -> Option<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(inside)
        .args(["config", "--get", "core.hooksPath"])
        .output()
        .ok()?;
    let path = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (output.status.success() && !path.is_empty()).then_some(path)
}

fn hooks_dir(start: &Path) -> Option<PathBuf> {
    for directory in start.ancestors() {
        let git = directory.join(".git");
        if git.is_dir() {
            return Some(git.join("hooks"));
        }
        if git.is_file() {
            let pointer = std::fs::read_to_string(&git).ok()?;
            let target = pointer.trim().strip_prefix("gitdir:")?.trim();
            return Some(directory.join(target).join("hooks"));
        }
    }
    None
}

#[cfg(unix)]
fn make_executable(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755));
}

#[cfg(windows)]
fn make_executable(_path: &Path) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_hooks_directory_of_a_plain_repository() {
        let home = std::env::temp_dir().join("sfcc-quota-guard-hooks-plain");
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(home.join(".git")).unwrap();
        std::fs::create_dir_all(home.join("cartridges")).unwrap();

        let found = hooks_dir(&home.join("cartridges"));
        assert_eq!(found, Some(home.join(".git").join("hooks")));

        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn follows_the_gitdir_pointer_of_a_worktree() {
        let home = std::env::temp_dir().join("sfcc-quota-guard-hooks-worktree");
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(home.join(".git"), "gitdir: ../real/.git/worktrees/one\n").unwrap();

        let found = hooks_dir(&home).expect("the pointer should be followed");
        assert!(found.ends_with("worktrees/one/hooks") || found.ends_with("worktrees\\one\\hooks"));

        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn the_body_steps_aside_when_the_tool_is_absent() {
        let body = body(false);
        assert!(body.contains("command -v sfcc-quota-guard"));
        assert!(body.contains("--changed-only"));
    }

    #[test]
    fn the_pre_push_body_diffs_against_a_ref() {
        assert!(body(true).contains("--since origin/main"));
    }
}
