//! Registered action names and read-only shell policy from tools/actions.py.
use crate::{Error, Value};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Backup,
    DeleteLogs,
    DeleteVideos,
    Branches,
    Checkout,
    Log,
    Pull,
    Download,
    ApplyReboot,
    RemoteAdd,
    RemoteSet,
    Reset,
    FactoryCheckout,
    FactoryFetch,
    Sync,
    Reboot,
    Rebuild,
    Calibration,
    CaptureTmux,
    SendTmux,
    Shell,
}
impl Action {
    pub fn parse(value: &Value) -> Result<Self, Value> {
        let normalized =
            crate::param_changes::text::stripped(value, true).unwrap_or_else(|_| Value::text(""));
        match normalized.string().unwrap_or_default().as_str() {
            "backup_settings" => Ok(Self::Backup),
            "delete_all_logs" => Ok(Self::DeleteLogs),
            "delete_all_videos" => Ok(Self::DeleteVideos),
            "git_branch_list" => Ok(Self::Branches),
            "git_checkout" => Ok(Self::Checkout),
            "git_log" => Ok(Self::Log),
            "git_pull" => Ok(Self::Pull),
            "git_download" => Ok(Self::Download),
            "git_apply_reboot" => Ok(Self::ApplyReboot),
            "git_remote_add" => Ok(Self::RemoteAdd),
            "git_remote_set" => Ok(Self::RemoteSet),
            "git_reset" => Ok(Self::Reset),
            "git_reset_repo_checkout" => Ok(Self::FactoryCheckout),
            "git_reset_repo_fetch" => Ok(Self::FactoryFetch),
            "git_sync" => Ok(Self::Sync),
            "reboot" => Ok(Self::Reboot),
            "rebuild_all" => Ok(Self::Rebuild),
            "reset_calib" => Ok(Self::Calibration),
            "send_tmux_log" => Ok(Self::CaptureTmux),
            "server_tmux_log" => Ok(Self::SendTmux),
            "shell_cmd" => Ok(Self::Shell),
            _ => Err(Value::object([
                ("ok", Value::Bool(false)),
                (
                    "error",
                    if !normalized.truth() {
                        Value::text("missing action")
                    } else {
                        let mut points: Vec<u32> =
                            "unknown action: ".chars().map(u32::from).collect();
                        if let Value::Text(action) = &normalized {
                            points.extend(action);
                        }
                        Value::Text(points)
                    },
                ),
                (
                    "error_code",
                    Value::text(if !normalized.truth() {
                        "MISSING_TOOL_ACTION"
                    } else {
                        "UNKNOWN_TOOL_ACTION"
                    }),
                ),
            ])),
        }
    }
}
pub(super) fn needs_repo_lock(action: &Value, body: &Value) -> Result<bool, Error> {
    let action = crate::param_changes::text::stripped(action, true)?;
    let Value::Text(points) = &action else {
        return Err(Error::Source("expected action text".into()));
    };
    let git_prefix = points.starts_with(&"git_".chars().map(u32::from).collect::<Vec<_>>());
    if git_prefix && !action.text_eq("git_log") || action.text_eq("rebuild_all") {
        return Ok(true);
    }
    if action.text_eq("shell_cmd") {
        let command = crate::param_changes::text::stripped(body.get("cmd"), true)?;
        if let Value::Text(points) = command {
            return Ok(points.starts_with(&"git ".chars().map(u32::from).collect::<Vec<_>>()));
        }
    }
    Ok(false)
}

use std::path::{Component, Path, PathBuf};

const BASE_REPO: &str = "/data/openpilot";
const ALLOWED_ROOTS: &[&str] = &[
    "/data/openpilot",
    "/data/media",
    "/data/carrot",
    "/tmp",
    "/var/log",
];
const DENIED_PREFIXES: &[&str] = &[
    "/data/params",
    "/persist",
    "/etc",
    "/root",
    "/proc",
    "/sys",
    "/dev",
];
const DENIED_NAMES: &[&str] = &[
    ".ssh",
    "id_rsa",
    "id_ed25519",
    "id_ecdsa",
    "private_upload.json",
];

fn normalize_path(raw: &str) -> PathBuf {
    let input = Path::new(raw);
    let base = if input.is_absolute() {
        input.to_path_buf()
    } else {
        Path::new(BASE_REPO).join(input)
    };
    let mut normalized = PathBuf::new();
    for component in base.components() {
        match component {
            Component::Prefix(prefix) => normalized.push(prefix.as_os_str()),
            Component::RootDir => normalized.push(component.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            Component::Normal(part) => normalized.push(part),
        }
    }
    normalized
}

fn path_is_safe(candidate: &Path) -> bool {
    if DENIED_PREFIXES
        .iter()
        .any(|prefix| candidate.starts_with(prefix))
    {
        return false;
    }
    if candidate.components().any(|component| {
        component
            .as_os_str()
            .to_str()
            .is_some_and(|name| DENIED_NAMES.contains(&name))
    }) {
        return false;
    }
    ALLOWED_ROOTS.iter().any(|root| candidate.starts_with(root))
}

fn check_read_path(raw: &str) -> bool {
    if raw.is_empty() || raw.contains('\0') {
        return false;
    }
    let normalized = normalize_path(raw);
    if !path_is_safe(&normalized) {
        return false;
    }
    if let Ok(resolved) = std::fs::canonicalize(&normalized) {
        if !path_is_safe(&resolved) {
            return false;
        }
    }
    true
}

fn check_git_branch(args: &[String]) -> Option<String> {
    let mut list_mode = false;
    let mut expect_value = false;
    for arg in args {
        if expect_value {
            expect_value = false;
            continue;
        }
        if matches!(
            arg.as_str(),
            "--contains" | "--no-contains" | "--merged" | "--no-merged" | "--points-at"
        ) {
            expect_value = true;
            continue;
        }
        if matches!(arg.as_str(), "-l" | "--list") {
            list_mode = true;
            continue;
        }
        if matches!(
            arg.as_str(),
            "-a" | "--all"
                | "-r"
                | "--remotes"
                | "-v"
                | "-vv"
                | "--verbose"
                | "--show-current"
                | "--no-color"
                | "--color"
                | "--abbrev"
                | "--no-abbrev"
                | "--column"
                | "--no-column"
                | "-i"
                | "--ignore-case"
        ) || [
            "--format=",
            "--sort=",
            "--contains=",
            "--no-contains=",
            "--merged=",
            "--no-merged=",
            "--points-at=",
            "--color=",
            "--abbrev=",
        ]
        .iter()
        .any(|prefix| arg.starts_with(prefix))
        {
            continue;
        }
        if arg.starts_with('-') || !list_mode {
            return Some(arg.clone());
        }
    }
    None
}

fn check_git_remote(args: &[String]) -> Option<String> {
    match args {
        [] => None,
        [flag] if matches!(flag.as_str(), "-v" | "--verbose") => None,
        [sub, name] if sub == "get-url" && !name.starts_with('-') => None,
        [sub, flag, name]
            if sub == "get-url"
                && matches!(flag.as_str(), "--push" | "--all")
                && !name.starts_with('-') =>
        {
            None
        }
        [sub, name] if sub == "show" && !name.starts_with('-') => None,
        [sub, flag, name] if sub == "show" && flag == "-n" && !name.starts_with('-') => None,
        [first, ..] => Some(first.clone()),
    }
}

pub(super) fn shell(argv: &[String]) -> Option<Value> {
    let failure = |error: String, code: &str, detail: &str| {
        Value::object([
            ("ok", Value::Bool(false)),
            ("error", Value::text(&error)),
            ("error_code", Value::text(code)),
            ("error_detail", Value::text(detail)),
        ])
    };
    let Some(top) = argv.first() else {
        return Some(failure("empty cmd".into(), "EMPTY_CMD", ""));
    };
    if !["cat", "df", "echo", "free", "git", "ls", "uptime"].contains(&top.as_str()) {
        return Some(failure(
            format!("not allowed: {top}"),
            "CMD_NOT_ALLOWED",
            top,
        ));
    }
    if matches!(top.as_str(), "cat" | "ls") {
        let mut after_sep = false;
        for arg in &argv[1..] {
            if !after_sep && arg == "--" {
                after_sep = true;
                continue;
            }
            if !after_sep && arg.starts_with('-') {
                continue;
            }
            if !check_read_path(arg) {
                return Some(failure(
                    format!("path not allowed: {arg}"),
                    "PATH_NOT_ALLOWED",
                    arg,
                ));
            }
        }
        return None;
    }
    if top != "git" {
        return None;
    }
    let Some(subcommand) = argv.get(1) else {
        return Some(failure(
            "missing git subcommand".into(),
            "GIT_CMD_NOT_ALLOWED",
            "",
        ));
    };
    if ![
        "branch",
        "diff",
        "log",
        "remote",
        "rev-parse",
        "show",
        "show-ref",
        "status",
    ]
    .contains(&subcommand.as_str())
    {
        return Some(failure(
            format!("git subcommand not allowed: {subcommand}"),
            "GIT_CMD_NOT_ALLOWED",
            subcommand,
        ));
    }
    let rest = &argv[2..];
    let mut after_sep = false;
    for arg in rest {
        if !after_sep && arg == "--" {
            after_sep = true;
            continue;
        }
        if after_sep {
            if (arg.starts_with('/') || arg.contains("..")) && !check_read_path(arg) {
                return Some(failure(
                    format!("path not allowed: {arg}"),
                    "PATH_NOT_ALLOWED",
                    arg,
                ));
            }
            continue;
        }
        let blocked_flag = matches!(
            arg.as_str(),
            "--output"
                | "-o"
                | "--ext-diff"
                | "--textconv"
                | "--open-files-in-pager"
                | "--exec"
                | "--no-index"
                | "--upload-pack"
                | "--receive-pack"
                | "--git-dir"
                | "--work-tree"
                | "--config-env"
        ) || (arg.starts_with("-o") && !arg.starts_with("--"))
            || [
                "--output=",
                "--open-files-in-pager=",
                "--exec=",
                "--upload-pack=",
                "--receive-pack=",
                "--git-dir=",
                "--work-tree=",
                "--config-env=",
            ]
            .iter()
            .any(|prefix| arg.starts_with(prefix));
        if blocked_flag {
            return Some(failure(
                format!("git option not allowed: {arg}"),
                "GIT_OPTION_NOT_ALLOWED",
                arg,
            ));
        }
    }
    match subcommand.as_str() {
        "branch" => {
            if let Some(arg) = check_git_branch(rest) {
                return Some(failure(
                    format!("git branch argument not allowed: {arg}"),
                    "GIT_OPTION_NOT_ALLOWED",
                    &arg,
                ));
            }
        }
        "remote" => {
            if let Some(arg) = check_git_remote(rest) {
                return Some(failure(
                    format!("git remote argument not allowed: {arg}"),
                    "GIT_OPTION_NOT_ALLOWED",
                    &arg,
                ));
            }
        }
        _ => {}
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| (*item).to_owned()).collect()
    }

    #[test]
    fn blocks_git_write_output_and_sensitive_path_bypasses() {
        for bad in [
            &["git", "diff", "--output=/tmp/pwn"][..],
            &["git", "diff", "--output", "/tmp/pwn"],
            &["git", "log", "--output=/tmp/pwn"],
            &["git", "show", "-o/tmp/pwn"],
            &["git", "diff", "--no-index", "/dev/null", "/etc/shadow"],
            &["git", "diff", "--ext-diff"],
            &["git", "branch", "-D", "main"],
            &["git", "branch", "-M", "a", "b"],
            &["git", "branch", "new-branch"],
            &["git", "remote", "set-url", "origin", "https://evil.example"],
            &["git", "remote", "add", "evil", "https://evil.example"],
            &["git", "remote", "remove", "origin"],
            &["git", "remote", "rename", "origin", "old"],
            &["cat", "/etc/shadow"],
            &["cat", "/root/.ssh/id_rsa"],
            &["cat", "/proc/self/environ"],
            &["cat", "/data/params/d/MapboxSecretKey"],
            &["cat", "../../etc/shadow"],
            &["ls", "/root/.ssh"],
            &["git", "log", "--", "../../etc/shadow"],
        ] {
            assert!(shell(&argv(bad)).is_some(), "expected block: {bad:?}");
        }
    }

    #[test]
    fn allows_legitimate_read_only_commands() {
        for ok in [
            &["git", "status"][..],
            &["git", "log", "--oneline", "-n", "5"],
            &["git", "diff", "HEAD~1", "--", "openpilot/common/version.h"],
            &["git", "branch", "-a"],
            &["git", "branch", "--show-current"],
            &["git", "branch", "--list", "release/*"],
            &["git", "remote", "-v"],
            &["git", "remote", "get-url", "origin"],
            &["cat", "README.md"],
            &["ls", "-la", "/data/media"],
            &["uptime"],
        ] {
            assert!(shell(&argv(ok)).is_none(), "expected allow: {ok:?}");
        }
    }
}
