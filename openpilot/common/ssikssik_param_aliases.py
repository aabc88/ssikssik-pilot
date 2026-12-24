import os
from pathlib import Path
import stat


PARAM_ALIASES = dict(line.split() for line in Path(__file__).with_suffix(".tsv").read_text(encoding="utf-8").splitlines())


def canonical_param_key(key: str) -> str:
  return PARAM_ALIASES.get(key, key)


def canonical_param_values(values: dict, aliases=PARAM_ALIASES) -> dict:
  if not any(old in values for old in aliases):
    return values
  result = values.copy()
  for old, new in aliases.items():
    if old in result:
      result.setdefault(new, result.pop(old))
  return result


def migrate_ssikssik_params(directory: Path) -> None:
  # Manager runs this before clear_all removes old keys and before defaults.
  changed = False
  for old, new in PARAM_ALIASES.items():
    source = directory / old
    try:
      if not stat.S_ISREG(source.lstat().st_mode):
        continue
      (directory / new).hardlink_to(source)
      changed = True
    except (FileNotFoundError, FileExistsError):
      continue
  if changed:
    fd = os.open(directory, os.O_RDONLY | os.O_DIRECTORY)
    try:
      os.fsync(fd)
    finally:
      os.close(fd)
