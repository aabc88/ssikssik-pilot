# /// script
# requires-python = ">=3.11"
# dependencies = ["tree-sitter==0.27.0", "tree-sitter-rust==0.24.2"]
# ///
"""List literal Rust unsafe sites, including disabled targets and macro bodies.

uv run rust/tools/unsafe_audit.py [--base REV] > sites.tsv
The base check flags additions or edits to enclosing functions for review.
It cannot validate foreign contracts, macro expansion or generated code.
"""
import argparse
import csv
import hashlib
import subprocess
import sys
from collections import Counter
from pathlib import Path

from tree_sitter import Language, Parser
import tree_sitter_rust

ROOT = Path(__file__).resolve().parents[2]
PARSER = Parser(Language(tree_sitter_rust.language()))


def git(*args):
  return subprocess.check_output(["git", *args], cwd=ROOT)


def walk(node, owner=None, scope=""):
  if node.type in {"function_item", "impl_item", "foreign_mod_item", "type_item", "macro_definition", "struct_item"}:
    owner = node
    name = node.child_by_field_name("name") or node.child_by_field_name("type")
    scope = name.text.decode() if name else node.type
  if node.type == "unsafe":
    context = owner or node.parent
    digest = hashlib.sha256(context.text).hexdigest()
    yield node.start_point.row + 1, node.parent.type, scope, digest
  for child in node.children:
    yield from walk(child, owner, scope)


def inventory(base):
  revision = None
  if base:
    revision = git("rev-parse", "--verify", "--end-of-options", base + "^{commit}").decode().strip()
    command = ["git", "grep", "-zl", "unsafe", revision, "--", "*.rs"]
    result = subprocess.run(command, cwd=ROOT, stdout=subprocess.PIPE)
    if result.returncode not in (0, 1):
      result.check_returncode()
    paths = result.stdout
  else:
    paths = git("ls-files", "-z", "--cached", "--others", "--exclude-standard")
  for path in sorted(set(paths.decode().split("\0"))):
    if revision:
      path = path.removeprefix(revision + ":")
    if not path.endswith(".rs"):
      continue
    if not base and ((ROOT / path).is_symlink() or not (ROOT / path).is_file()):
      continue
    if base:
      data = git("show", f"{revision}:{path}")
    else:
      data = (ROOT / path).read_bytes()
    if b"unsafe" not in data:
      continue
    tree = PARSER.parse(data)
    if tree.root_node.has_error:
      raise ValueError(f"Rust syntax not understood in {path}")
    lines = data.decode().split("\n")
    for line, kind, scope, digest in walk(tree.root_node):
      yield path, line, kind, scope, digest, lines[line - 1].strip()


def key(row):
  return row[0], *row[2:5]


def main():
  cli = argparse.ArgumentParser(description=__doc__)
  cli.add_argument("--base")
  base = cli.parse_args().base
  prior = Counter(map(key, inventory(base))) if base else Counter()
  out = csv.writer(sys.stdout, delimiter="\t", lineterminator="\n")
  out.writerow(["path", "line", "syntax", "scope", "context_sha256", "source"])
  counts = Counter()
  changed = 0
  for row in inventory(None):
    out.writerow(row)
    counts["vendor" if row[0].startswith("rust/vendor/") else "project"] += 1
    if base:
      prior[key(row)] -= 1
      if prior[key(row)] < 0:
        print(f"Review {row[0]}:{row[1]} {row[3]}", file=sys.stderr)
        changed += 1
  print(dict(counts), file=sys.stderr)
  return int(bool(changed))


if __name__ == "__main__":
  sys.exit(main())
