"""Shared tool action policy.

Keep dispatcher behavior in dispatcher.py, but keep action names and the
free-form shell command policy in one small module.
"""
from __future__ import annotations

import os
from typing import Iterable, List, Optional, Tuple


KNOWN_TOOL_ACTIONS = {
  "backup_settings",
  "delete_all_logs",
  "delete_all_videos",
  "git_branch_list",
  "git_checkout",
  "git_log",
  "git_pull",
  "git_download",
  "git_apply_reboot",
  "git_remote_add",
  "git_remote_set",
  "git_reset",
  "git_reset_repo_checkout",
  "git_reset_repo_fetch",
  "git_sync",
  "reboot",
  "rebuild_all",
  "reset_calib",
  "send_tmux_log",
  "server_tmux_log",
  "shell_cmd",
}

READ_ONLY_SHELL_COMMANDS = {"cat", "df", "echo", "free", "git", "ls", "uptime"}
READ_ONLY_GIT_COMMANDS = {
  "branch",
  "diff",
  "log",
  "remote",
  "rev-parse",
  "show",
  "show-ref",
  "status",
}
_BASE_REPO = "/data/openpilot"
_ALLOWED_READ_ROOTS = (
  "/data/openpilot",
  "/data/media",
  "/data/carrot",
  "/tmp",
  "/var/log",
)
_DENIED_READ_PREFIXES = (
  "/data/params",
  "/persist",
  "/etc",
  "/root",
  "/proc",
  "/sys",
  "/dev",
)
_DENIED_PATH_NAMES = frozenset({".ssh", "id_rsa", "id_ed25519", "id_ecdsa", "private_upload.json"})
_BLOCKED_GIT_FLAGS = frozenset({
  "--output",
  "-o",
  "--ext-diff",
  "--textconv",
  "--open-files-in-pager",
  "--exec",
  "--no-index",
  "--upload-pack",
  "--receive-pack",
  "--git-dir",
  "--work-tree",
  "--config-env",
})
_BLOCKED_GIT_FLAG_PREFIXES = (
  "--output=",
  "--open-files-in-pager=",
  "--exec=",
  "--upload-pack=",
  "--receive-pack=",
  "--git-dir=",
  "--work-tree=",
  "--config-env=",
)
_BRANCH_SAFE_FLAGS = frozenset({
  "-a", "--all", "-r", "--remotes", "-v", "-vv", "--verbose",
  "--show-current", "--no-color", "--color", "--abbrev", "--no-abbrev",
  "--column", "--no-column", "-i", "--ignore-case",
})
_BRANCH_VALUE_FLAGS = frozenset({"--contains", "--no-contains", "--merged", "--no-merged", "--points-at"})
_BRANCH_PREFIX_FLAGS = (
  "--format=", "--sort=", "--contains=", "--no-contains=", "--merged=",
  "--no-merged=", "--points-at=", "--color=", "--abbrev=",
)


def _is_under(candidate: str, root: str) -> bool:
  return candidate == root or candidate.startswith(root + "/")


def _path_is_safe(candidate: str) -> bool:
  if any(_is_under(candidate, prefix) for prefix in _DENIED_READ_PREFIXES):
    return False
  parts = [part for part in candidate.split("/") if part]
  if any(part in _DENIED_PATH_NAMES for part in parts):
    return False
  return any(_is_under(candidate, root) for root in _ALLOWED_READ_ROOTS)


def _check_read_path(raw: str) -> bool:
  if not raw or "\x00" in raw:
    return False
  base = raw if os.path.isabs(raw) else os.path.join(_BASE_REPO, raw)
  normalized = os.path.normpath(base)
  if not _path_is_safe(normalized):
    return False
  if os.path.lexists(normalized):
    resolved = os.path.realpath(normalized)
    if not _path_is_safe(resolved):
      return False
  return True


def _check_git_branch(args: List[str]) -> Optional[str]:
  list_mode = False
  expect_value = False
  for arg in args:
    if expect_value:
      expect_value = False
      continue
    if arg in _BRANCH_VALUE_FLAGS:
      expect_value = True
      continue
    if arg in ("-l", "--list"):
      list_mode = True
      continue
    if arg in _BRANCH_SAFE_FLAGS or arg.startswith(_BRANCH_PREFIX_FLAGS):
      continue
    if arg.startswith("-") or not list_mode:
      return arg
  return None


def _check_git_remote(args: List[str]) -> Optional[str]:
  if not args:
    return None
  if len(args) == 1 and args[0] in ("-v", "--verbose"):
    return None
  if len(args) == 2 and args[0] == "get-url" and not args[1].startswith("-"):
    return None
  if len(args) == 3 and args[0] == "get-url" and args[1] in ("--push", "--all") and not args[2].startswith("-"):
    return None
  if len(args) == 2 and args[0] == "show" and not args[1].startswith("-"):
    return None
  if len(args) == 3 and args[0] == "show" and args[1] == "-n" and not args[2].startswith("-"):
    return None
  return args[0]


def normalize_action(action: object) -> str:
  return str(action or "").strip()


def is_known_action(action: object) -> bool:
  return normalize_action(action) in KNOWN_TOOL_ACTIONS


def validate_action(action: object) -> Optional[Tuple[str, str]]:
  normalized = normalize_action(action)
  if normalized:
    if normalized in KNOWN_TOOL_ACTIONS:
      return None
    return f"unknown action: {normalized}", "UNKNOWN_TOOL_ACTION"
  return "missing action", "MISSING_TOOL_ACTION"


def validate_shell_argv(argv: Iterable[str]) -> Optional[Tuple[str, str, str]]:
  parts: List[str] = [str(part) for part in argv]
  if not parts:
    return "empty cmd", "EMPTY_CMD", ""

  top = parts[0]
  if top not in READ_ONLY_SHELL_COMMANDS:
    return f"not allowed: {top}", "CMD_NOT_ALLOWED", top

  if top in ("cat", "ls"):
    after_sep = False
    for arg in parts[1:]:
      if not after_sep and arg == "--":
        after_sep = True
        continue
      if not after_sep and arg.startswith("-"):
        continue
      if not _check_read_path(arg):
        return f"path not allowed: {arg}", "PATH_NOT_ALLOWED", arg
    return None

  if top != "git":
    return None

  if len(parts) < 2:
    return "missing git subcommand", "GIT_CMD_NOT_ALLOWED", ""

  subcommand = parts[1]
  if subcommand not in READ_ONLY_GIT_COMMANDS:
    return f"git subcommand not allowed: {subcommand}", "GIT_CMD_NOT_ALLOWED", subcommand

  rest = parts[2:]
  after_sep = False
  for arg in rest:
    if not after_sep and arg == "--":
      after_sep = True
      continue
    if after_sep:
      if (arg.startswith("/") or ".." in arg) and not _check_read_path(arg):
        return f"path not allowed: {arg}", "PATH_NOT_ALLOWED", arg
      continue
    if (
      arg in _BLOCKED_GIT_FLAGS
      or (arg.startswith("-o") and not arg.startswith("--"))
      or arg.startswith(_BLOCKED_GIT_FLAG_PREFIXES)
    ):
      return f"git option not allowed: {arg}", "GIT_OPTION_NOT_ALLOWED", arg

  if subcommand == "branch":
    bad = _check_git_branch(rest)
    if bad is not None:
      return f"git branch argument not allowed: {bad}", "GIT_OPTION_NOT_ALLOWED", bad
  elif subcommand == "remote":
    bad = _check_git_remote(rest)
    if bad is not None:
      return f"git remote argument not allowed: {bad}", "GIT_OPTION_NOT_ALLOWED", bad

  return None
