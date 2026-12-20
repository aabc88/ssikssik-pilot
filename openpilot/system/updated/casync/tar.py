import os
import pathlib
import tarfile
from typing import IO
from collections.abc import Callable


def _safe_tar_filter(member: tarfile.TarInfo, dest_path: str) -> tarfile.TarInfo:
  """Reject traversal, device nodes, and links escaping the target directory."""
  dest_root = os.path.realpath(dest_path)
  name = member.name
  if not name or "\x00" in name or os.path.isabs(name):
    raise tarfile.AbsolutePathError(member)

  target_path = os.path.realpath(os.path.join(dest_root, name))
  if os.path.commonpath([dest_root, target_path]) != dest_root:
    raise tarfile.OutsideDestinationError(member, target_path)

  if member.isdev():
    raise tarfile.SpecialFileError(member)

  if member.issym():
    link_target = member.linkname
    if not link_target or "\x00" in link_target or os.path.isabs(link_target):
      raise tarfile.AbsoluteLinkError(member)
    resolved_link = os.path.realpath(os.path.join(os.path.dirname(target_path), link_target))
    if os.path.commonpath([dest_root, resolved_link]) != dest_root:
      raise tarfile.LinkOutsideDestinationError(member, resolved_link)
  elif member.islnk():
    link_target = member.linkname
    if not link_target or "\x00" in link_target or os.path.isabs(link_target):
      raise tarfile.AbsoluteLinkError(member)
    resolved_link = os.path.realpath(os.path.join(dest_root, link_target))
    if os.path.commonpath([dest_root, resolved_link]) != dest_root:
      raise tarfile.LinkOutsideDestinationError(member, resolved_link)
  elif not (member.isreg() or member.isdir()):
    raise tarfile.SpecialFileError(member)

  return member.replace(mode=member.mode & 0o777, deep=False)


def include_default(_) -> bool:
  return True


def create_tar_archive(filename: pathlib.Path, directory: pathlib.Path, include: Callable[[pathlib.Path], bool] = include_default):
  """Creates a tar archive of a directory"""

  with tarfile.open(filename, 'w') as tar:
    for file in sorted(directory.rglob("*"), key=lambda f: f.stat().st_size if f.is_file() else 0, reverse=True):
      if not include(file):
        continue
      relative_path = str(file.relative_to(directory))
      if file.is_symlink():
        info = tarfile.TarInfo(relative_path)
        info.type = tarfile.SYMTYPE
        info.linkpath = str(file.readlink())
        tar.addfile(info)

      elif file.is_file():
        info = tarfile.TarInfo(relative_path)
        info.size = file.stat().st_size
        info.type = tarfile.REGTYPE
        info.mode = file.stat().st_mode
        with file.open('rb') as f:
          tar.addfile(info, f)


def extract_tar_archive(fh: IO[bytes], directory: pathlib.Path):
  """Extracts a tar archive to a directory"""

  with tarfile.open(fileobj=fh, mode='r') as tar:
    tar.extractall(str(directory), filter=_safe_tar_filter)
