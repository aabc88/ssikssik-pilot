from __future__ import annotations

import ast
import importlib.util
import io
import lzma
import os
import pathlib
import re
import struct
import sys
import tarfile
import tempfile
import threading
import types
import unittest
import urllib.request
from unittest import mock

REPO_ROOT = pathlib.Path(__file__).resolve().parents[5]
if str(REPO_ROOT) not in sys.path:
  sys.path.insert(0, str(REPO_ROOT))


def _load_module(name: str, rel_path: str):
  spec = importlib.util.spec_from_file_location(name, REPO_ROOT / rel_path)
  assert spec is not None and spec.loader is not None
  module = importlib.util.module_from_spec(spec)
  spec.loader.exec_module(module)
  return module


def _load_function_from_source(rel_path: str, func_name: str, extra_globals: dict | None = None):
  path = REPO_ROOT / rel_path
  source = path.read_text(encoding="utf-8")
  tree = ast.parse(source, filename=str(path))
  node = next(
    item for item in tree.body
    if isinstance(item, ast.FunctionDef) and item.name == func_name
  )
  module_ast = ast.Module(body=[node], type_ignores=[])
  namespace: dict = {}
  if extra_globals:
    namespace.update(extra_globals)
  exec(compile(module_ast, str(path), "exec"), namespace)
  return namespace[func_name]


class TestSecurityHardening(unittest.TestCase):
  def test_casync_tar_filter_blocks_escapes_and_allows_relative_symlink(self):
    tar_mod = _load_module("test_casync_tar", "openpilot/system/updated/casync/tar.py")

    with tempfile.TemporaryDirectory() as tmp:
      dest = pathlib.Path(tmp) / "out"
      dest.mkdir()

      # Legitimate regular file (setuid bit must be stripped) + intra-dir relative symlink.
      buf = io.BytesIO()
      with tarfile.open(fileobj=buf, mode="w") as tf:
        data = b"ok"
        info = tarfile.TarInfo("dir/file.txt")
        info.size = len(data)
        info.mode = 0o4755
        tf.addfile(info, io.BytesIO(data))

        link = tarfile.TarInfo("dir/link.txt")
        link.type = tarfile.SYMTYPE
        link.linkname = "file.txt"
        tf.addfile(link)
      buf.seek(0)
      tar_mod.extract_tar_archive(buf, dest)
      extracted = dest / "dir/file.txt"
      self.assertEqual(extracted.read_bytes(), b"ok")
      self.assertEqual(extracted.stat().st_mode & 0o4000, 0)
      self.assertEqual(os.readlink(dest / "dir/link.txt"), "file.txt")

      malicious_cases = []

      # Parent traversal
      b = io.BytesIO()
      with tarfile.open(fileobj=b, mode="w") as tf:
        info = tarfile.TarInfo("../escape.txt")
        info.size = 1
        tf.addfile(info, io.BytesIO(b"x"))
      malicious_cases.append(("traversal", b.getvalue()))

      # Absolute path
      b = io.BytesIO()
      with tarfile.open(fileobj=b, mode="w") as tf:
        info = tarfile.TarInfo("/tmp/abs_escape.txt")
        info.size = 1
        tf.addfile(info, io.BytesIO(b"x"))
      malicious_cases.append(("absolute", b.getvalue()))

      # Escaping symlink
      b = io.BytesIO()
      with tarfile.open(fileobj=b, mode="w") as tf:
        info = tarfile.TarInfo("dir/evil_link")
        info.type = tarfile.SYMTYPE
        info.linkname = "../../outside"
        tf.addfile(info)
      malicious_cases.append(("escaping_symlink", b.getvalue()))

      # Absolute symlink
      b = io.BytesIO()
      with tarfile.open(fileobj=b, mode="w") as tf:
        info = tarfile.TarInfo("abs_link")
        info.type = tarfile.SYMTYPE
        info.linkname = "/etc/passwd"
        tf.addfile(info)
      malicious_cases.append(("abs_symlink", b.getvalue()))

      # FIFO / special device
      b = io.BytesIO()
      with tarfile.open(fileobj=b, mode="w") as tf:
        info = tarfile.TarInfo("fifo")
        info.type = tarfile.FIFOTYPE
        tf.addfile(info)
      malicious_cases.append(("fifo", b.getvalue()))

      for label, raw in malicious_cases:
        with self.subTest(case=label):
          with self.assertRaises(tarfile.FilterError):
            tar_mod.extract_tar_archive(io.BytesIO(raw), dest)

  def test_casync_remote_chunk_reader_bounds_decompression(self):
    # Stub requests & Crypto only if unavailable on macOS.
    fake_requests = types.SimpleNamespace(Session=lambda: None, get=None)
    fake_sha = types.SimpleNamespace(new=None)
    fake_crypto = types.ModuleType("Crypto")
    fake_crypto_hash = types.ModuleType("Crypto.Hash")
    fake_crypto_hash.SHA512 = fake_sha
    fake_common = types.SimpleNamespace(create_casync_tar_package=lambda *args, **kwargs: None)
    with mock.patch.dict(sys.modules, {
      "requests": sys.modules.get("requests", fake_requests),
      "Crypto": sys.modules.get("Crypto", fake_crypto),
      "Crypto.Hash": sys.modules.get("Crypto.Hash", fake_crypto_hash),
      "openpilot.system.updated.casync.common": fake_common,
    }):
      casync_mod = _load_module("test_casync_mod", "openpilot/system/updated/casync/casync.py")

    with tempfile.TemporaryDirectory() as tmp:
      store = pathlib.Path(tmp)
      sha = bytes.fromhex("ab" * 32)
      chunk_dir = store / sha.hex()[:4]
      chunk_dir.mkdir()
      payload = b"A" * 4096
      (chunk_dir / f"{sha.hex()}.cacnk").write_bytes(lzma.compress(payload))

      reader = casync_mod.RemoteChunkReader(str(store))
      ok = reader.read(casync_mod.Chunk(sha, 0, len(payload)))
      self.assertEqual(ok, payload)
      with self.assertRaises(ValueError):
        reader.read(casync_mod.Chunk(sha, 0, 1024))

  def test_tools_shell_policy_blocks_bypasses_and_allows_readonly(self):
    actions = _load_module("test_tools_actions", "openpilot/selfdrive/ssikssik/server/features/tools/actions.py")

    for bad in (
      ["git", "diff", "--output=/tmp/pwn"],
      ["git", "diff", "--output", "/tmp/pwn"],
      ["git", "log", "--output=/tmp/pwn"],
      ["git", "show", "-o/tmp/pwn"],
      ["git", "diff", "--no-index", "/dev/null", "/etc/shadow"],
      ["git", "diff", "--ext-diff"],
      ["git", "branch", "-D", "main"],
      ["git", "branch", "-M", "a", "b"],
      ["git", "branch", "new-branch"],
      ["git", "remote", "set-url", "origin", "https://evil.example"],
      ["git", "remote", "add", "evil", "https://evil.example"],
      ["git", "remote", "remove", "origin"],
      ["git", "remote", "rename", "origin", "old"],
      ["cat", "/etc/shadow"],
      ["cat", "/root/.ssh/id_rsa"],
      ["cat", "/proc/self/environ"],
      ["cat", "/data/params/d/MapboxSecretKey"],
      ["cat", "../../etc/shadow"],
      ["ls", "/root/.ssh"],
      ["git", "log", "--", "../../etc/shadow"],
    ):
      with self.subTest(bad=bad):
        self.assertIsNotNone(actions.validate_shell_argv(bad))

    for ok in (
      ["git", "status"],
      ["git", "log", "--oneline", "-n", "5"],
      ["git", "diff", "HEAD~1", "--", "openpilot/common/version.h"],
      ["git", "branch", "-a"],
      ["git", "branch", "--show-current"],
      ["git", "branch", "--list", "release/*"],
      ["git", "remote", "-v"],
      ["git", "remote", "get-url", "origin"],
      ["cat", "README.md"],
      ["ls", "-la", "/data/media"],
      ["uptime"],
    ):
      with self.subTest(ok=ok):
        self.assertIsNone(actions.validate_shell_argv(ok))

  def test_recovery_origin_ws_limit_pin_race_and_no_embedded_secret(self):
    recovery = _load_module("test_recovery_server", "openpilot/selfdrive/ssikssik/recovery/server.py")

    # No embedded webhook secret
    with mock.patch.dict(os.environ, {
      "CARROT_SUPPORT_DISCORD_WEBHOOK_URL": "",
      "CARROT_DISCORD_WEBHOOK_URL": "",
      "DISCORD_WEBHOOK_URL": "",
    }, clear=False):
      self.assertEqual(recovery._support_webhook_url(), "")
    self.assertEqual(recovery.EXCEPTION_DISCORD_WEBHOOK_OBFUSCATED, "")

    # Same-origin check
    self.assertIsNone(recovery._check_same_origin({"Host": "192.168.0.5:6999"}))
    self.assertIsNone(recovery._check_same_origin({
      "Host": "192.168.0.5:6999",
      "Origin": "http://192.168.0.5:6999",
      "Sec-Fetch-Site": "same-origin",
    }))
    self.assertIsNone(recovery._check_same_origin({
      "Host": "127.0.0.1:6999",
      "Origin": "http://localhost:6999",
    }))
    self.assertIsNotNone(recovery._check_same_origin({
      "Host": "192.168.0.5:6999",
      "Origin": "https://evil.example",
    }))
    self.assertIsNotNone(recovery._check_same_origin({
      "Host": "127.0.0.1:6999",
      "Origin": "http://127.0.0.1:6999",
      "Sec-Fetch-Site": "cross-site",
    }))
    self.assertIsNotNone(recovery._check_same_origin({
      "Host": "127.0.0.1:6999",
      "Origin": "null",
    }))

    # Oversized 64-bit WebSocket frame rejected before allocating/reading payload
    header = bytes([0x81, 0x7F]) + struct.pack("!Q", 64 * 1024 * 1024)
    fake_handler = types.SimpleNamespace(rfile=io.BytesIO(header), wfile=io.BytesIO())
    conn = recovery.WsConn(fake_handler)
    with self.assertRaises(recovery.WsClosed):
      conn.read_message()

    # Concurrent PIN failure lockout
    class FakeConn:
      def __init__(self):
        self.closed = False
        self.messages = []

      def send_json(self, payload):
        self.messages.append(payload)
        return True

      def close(self):
        self.closed = True

    mgr = recovery.SupportManager()
    session = recovery.SupportSession("sid", "123456", "", 1800, "approve_each", 30)
    barrier = threading.Barrier(10)
    results = []
    results_lock = threading.Lock()

    def attempt():
      c = FakeConn()
      barrier.wait()
      res = mgr.guest_auth(c, session, "000000")
      with results_lock:
        results.append(res)

    threads = [threading.Thread(target=attempt) for _ in range(10)]
    for t in threads:
      t.start()
    for t in threads:
      t.join()
    self.assertEqual(session.pin_failures, recovery.PIN_FAILURE_LIMIT)
    self.assertEqual(mgr.guest_auth(FakeConn(), session, "123456"), "closed")

    # Detached HEAD git_sync must not delete local branches
    with mock.patch.object(recovery, "_run_exec", side_effect=[
      (0, ""),
      (0, "main\nfeature\n"),
    ]):
      self.assertEqual(recovery._git_command("git_sync", {}), "git fetch --all --prune")
    with mock.patch.object(recovery, "_run_exec", side_effect=[
      (0, "main\n"),
      (0, "main\nfeature\n"),
    ]):
      self.assertEqual(
        recovery._git_command("git_sync", {}),
        "git branch -D -- feature && git fetch --all --prune",
      )

  def test_server_config_has_no_embedded_discord_webhooks(self):
    config = _load_module("test_server_config", "openpilot/selfdrive/ssikssik/server/config.py")
    self.assertEqual(config.DASHCAM_DEFAULT_DISCORD_WEBHOOK, "")
    self.assertEqual(config.VISION_DIAG_DEFAULT_DISCORD_WEBHOOK, "")

  def test_popular_values_and_support_discord_have_no_embedded_secrets(self):
    pv_src = (REPO_ROOT / "openpilot/selfdrive/ssikssik/server/services/popular_values.py").read_text(encoding="utf-8")
    self.assertIn("_DEFAULT_CF_ACCESS_ID_BYTES: tuple[int, ...] = ()", pv_src)
    self.assertIn("_DEFAULT_CF_ACCESS_SECRET_BYTES: tuple[int, ...] = ()", pv_src)

    sd_src = (REPO_ROOT / "openpilot/selfdrive/ssikssik/server/services/support_discord.py").read_text(encoding="utf-8")
    self.assertNotIn("CxUGAhxO", sd_src)
    self.assertNotIn("_OBFUSCATION_KEY", sd_src)

  def test_params_secret_exclusions_and_pinned_pip(self):
    params_src = (REPO_ROOT / "openpilot/selfdrive/ssikssik/server/services/params.py").read_text(encoding="utf-8")
    for key in (
      "AccessToken",
      "AssistNowToken",
      "SsikssikExceptionDiscordWebhookUrl",
      "CarrotParamValueCfId",
      "CarrotParamValueCfSecret",
      "GithubSshKeys",
      "MapboxSecretKey",
    ):
      self.assertIn(f'"{key}"', params_src)
    self.assertIn('"--only-binary=:all:"', params_src)
    self.assertIn('==1.2.0', params_src)

  def test_setup_scripts_enforce_https_only_urls(self):
    for rel in ("openpilot/system/ui/mici_setup.py", "openpilot/system/ui/tici_setup.py"):
      with self.subTest(script=rel):
        fn = _load_function_from_source(rel, "_normalize_https_url", {"re": re, "urlparse": __import__("urllib.parse").parse.urlparse})
        self.assertEqual(fn("commaai/openpilot"), "https://installer.comma.ai/commaai/openpilot")
        self.assertEqual(fn("https://example.com/inst"), "https://example.com/inst")
        self.assertEqual(fn("example.com/inst"), "https://example.com/inst")
        for bad in ("http://example.com/inst", "file:///etc/passwd", "ftp://example.com/inst"):
          with self.assertRaises(ValueError):
            fn(bad)

  def test_https_only_redirect_handler_blocks_downgrade(self):
    tree = ast.parse((REPO_ROOT / "openpilot/selfdrive/ssikssik/server/services/support_tunnel.py").read_text(encoding="utf-8"))
    cls_node = next(n for n in tree.body if isinstance(n, ast.ClassDef) and n.name == "_HttpsOnlyRedirectHandler")
    ns = {"urllib": __import__("urllib"), "urlparse": __import__("urllib.parse").parse.urlparse}
    exec(compile(ast.Module(body=[cls_node], type_ignores=[]), "support_tunnel.py", "exec"), ns)
    handler = ns["_HttpsOnlyRedirectHandler"]()
    req = urllib.request.Request("https://github.com/cloudflare/cloudflared")
    with self.assertRaises(RuntimeError):
      handler.redirect_request(req, None, 302, "Found", {}, "http://evil.example/bin")

  def test_upload_server_session_rate_bucket_is_bounded(self):
    tree = ast.parse((REPO_ROOT / "tools/ssikssik_upload_server/server.py").read_text(encoding="utf-8"))
    cls_node = next(n for n in tree.body if isinstance(n, ast.ClassDef) and n.name == "UploadService")
    methods = {
      n.name: n for n in cls_node.body
      if isinstance(n, ast.FunctionDef) and n.name in ("_prune_session_issues", "_check_session_rate")
    }
    ns = {
      "time": __import__("time"),
      "deque": __import__("collections").deque,
      "web": types.SimpleNamespace(HTTPTooManyRequests=RuntimeError),
    }
    exec(compile(ast.Module(body=list(methods.values()), type_ignores=[]), "server.py", "exec"), ns)

    fake = types.SimpleNamespace(
      config=types.SimpleNamespace(
        session_issue_window_seconds=600,
        session_issue_limit=5,
        max_tracked_rate_ips=3,
      ),
      _session_issues=__import__("collections").OrderedDict(),
    )
    fake._prune_session_issues = lambda now: ns["_prune_session_issues"](fake, now)
    for ip in ("1.1.1.1", "2.2.2.2", "3.3.3.3", "4.4.4.4"):
      ns["_check_session_rate"](fake, ip)
    self.assertLessEqual(len(fake._session_issues), 3)
    self.assertNotIn("1.1.1.1", fake._session_issues)
    self.assertIn("4.4.4.4", fake._session_issues)


if __name__ == "__main__":
  unittest.main()
