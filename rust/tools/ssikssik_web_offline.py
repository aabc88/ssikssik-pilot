"""Exercise the packaged Rust web process without a Python runtime, shell or host files.

On a disposable Linux build host, run in a private network namespace with only
loopback up. The *driver* uses Python, git, ldd, strace and bubblewrap. The
server sees only tracked web assets, its executable, its libraries and tmpfs.
Example: python3 rust/tools/ssikssik_web_offline.py /path/to/openpilot-ssikssik-server
"""
import argparse
import gzip
import http.client
import json
import os
import re
import shutil
import socket
import subprocess
import tempfile
import time
from contextlib import closing, contextmanager
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
WEB = Path("openpilot/selfdrive/ssikssik/web")
SERVER = Path("rust/bin/openpilot-ssikssik-server")
STATIC = ("/js/generated/app.js", "/js/generated/drive.js", "/js/generated/settings.js",
          "/css/generated/settings.css", "/js/pages/obd_diag.js", "/js/realtime/vision_state.js")


def require(ok, reason):
  if not ok:
    raise RuntimeError(reason)


def check_host():
  require(os.geteuid() != 0 and {name for _, name in socket.if_nameindex()} == {"lo"},
          "run as a non-root user inside an isolated loopback-only network namespace")
  require(not any(Path(p).exists() for p in ("/TICI", "/AGNOS", "/data/openpilot")), "build hosts only")


def copy_assets(root):
  paths = [WEB, "openpilot/selfdrive/assets", "openpilot/selfdrive/ssikssik_settings.json"]
  tracked = subprocess.check_output(["git", "-C", ROOT, "ls-files", "-z", "--", *paths])
  count = 0
  for name in tracked.decode().split("\0"):
    if not name or "/tests/" in name or ("/src/" in name and not name.endswith(".json")) or name.endswith((".py", ".mjs", ".pyc")):
      continue
    source = ROOT / name
    require(source.resolve().is_relative_to(ROOT), "asset outside source tree")
    (root / name).parent.mkdir(parents=True, exist_ok=True)
    shutil.copyfile(source, root / name)
    count += 1
  (root / "rust").mkdir()
  # Only the presence of the manifest selects the immutable StaticWeb mode.
  (root / "rust/runtime-manifest.json").write_text("{}")
  return count


def prepare(root, binary):
  for mount in ("proc", "dev", "tmp", "data"):
    (root / mount).mkdir()
  (root / "trace").touch()
  count = copy_assets(root)
  (root / SERVER.parent).mkdir(parents=True)
  shutil.copyfile(binary, root / SERVER)
  (root / SERVER).chmod(0o555)
  zone = root / "usr/share/zoneinfo/UTC"
  zone.parent.mkdir(parents=True)
  shutil.copyfile("/usr/share/zoneinfo/UTC", zone)
  libs = set()
  for program in (binary, Path(shutil.which("strace"))):
    deps = subprocess.check_output(["ldd", program], text=True)
    require("not found" not in deps, "incomplete build host libraries")
    for lib in re.findall(r"(?:^|\s)(/[^\s]+)\s+\(0x", deps):
      # The standalone launcher loads bundled codecs from rust/bin/lib.
      # The build host may instead resolve them via its SDK's LD_LIBRARY_PATH.
      name = Path(lib).name
      if name.startswith(("libavcodec.", "libavformat.", "libavutil.", "libswresample.", "libvpx.", "libx264.")):
        dest = root / SERVER.parent / "lib" / name
      else:
        dest = root / lib.lstrip("/")
      dest.parent.mkdir(parents=True, exist_ok=True)
      if not dest.exists():
        shutil.copyfile(lib, dest)
        dest.chmod(0o555)
      if program == binary:
        libs.add(name)
  print(json.dumps({"assets": count, "server_libraries": sorted(libs)}))


def request(port, path, expected=200):
  with closing(http.client.HTTPConnection("127.0.0.1", port, timeout=6)) as conn:
    conn.request("GET", path, headers={"Accept-Encoding": "br, gzip" if path in STATIC else "gzip"})
    response = conn.getresponse()
    data = response.read()
    if response.getheader("Content-Encoding") == "gzip":
      data = gzip.decompress(data)
    require(response.status == expected, f"{path} returned {response.status}, expected {expected}")
    return response, data


@contextmanager
def absent(path):
  hidden = path.with_name(path.name + ".offline-test")
  path.rename(hidden)
  try:
    yield
  finally:
    hidden.rename(path)


@contextmanager
def serve(root, failure=None):
  with socket.socket() as sock:
    sock.bind(("127.0.0.1", 0))
    port = sock.getsockname()[1]
  env = {"HOME": "/tmp", "PATH": "/bin:/usr/bin", "OPENPILOT_ROOT": "/", "BASEDIR": "/",
         "LD_LIBRARY_PATH": f"/{SERVER.parent}/lib",
         "SIMULATION": "1", "PARAMS_ROOT": "/data/params", "CARROT_DATA_DIR": "/data/carrot",
         "JETLINK_MODEL_CACHE": "/data/cache", "CARROT_BIG_MODEL_DIR": "/data/models"}
  cmd = ["bwrap", "--die-with-parent", "--unshare-pid", "--unshare-ipc", "--ro-bind", root, "/",
         "--proc", "/proc", "--dev", "/dev", "--tmpfs", "/dev/shm", "--tmpfs", "/data", "--tmpfs", "/tmp",
         "--ro-bind", root / "usr/share/zoneinfo/UTC", "/data/etc/localtime",
         "--ro-bind", shutil.which("strace"), "/trace", "--chdir", "/", "--clearenv"]
  for key, value in env.items():
    cmd.extend(["--setenv", key, value])
  cmd.extend(["/trace", "-f", "-qq", "-e", "trace=execve,execveat", f"/{SERVER}", "--host", "127.0.0.1", "--port", str(port)])
  with tempfile.TemporaryFile(mode="w+") as log:
    proc = subprocess.Popen(cmd, stdout=log, stderr=log, stdin=subprocess.DEVNULL)
    started = False
    try:
      for _ in range(120):
        if proc.poll() is not None:
          log.seek(0)
          tail = log.read()[-1200:]
          require(failure and proc.returncode != 0 and failure in tail, f"unexpected startup exit: {tail}")
          started = True
          yield None
          return
        try:
          with socket.create_connection(("127.0.0.1", port), timeout=.25):
            break
        except ConnectionRefusedError:
          time.sleep(.05)
      else:
        raise TimeoutError("web server did not start")
      require(failure is None, f"startup succeeded without {failure}")
      started = True
      yield port
      require(proc.poll() is None, "server exited during test")
    finally:
      if proc.poll() is None:
        proc.terminate()
        try:
          proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
          proc.kill()
          proc.wait()
      log.seek(0)
      data = log.read()
      calls = re.findall(r'execve(?:at)?\((?:[^"]*, )?"([^"]+)"', data)
      print("exec", sorted(set(calls)))
      if started:
        require(f"/{SERVER}" in calls and not any("python" in c.lower() for c in calls), "missing trace or Python invoked")


def verify_timezone(port, available):
  # The isolated server has no sudo or date executable. Only the temporary
  # zone file is varied. A valid clock must stay within the no-op threshold.
  with closing(http.client.HTTPConnection("127.0.0.1", port, timeout=6)) as conn:
    body = json.dumps({"epoch_ms": int(time.time() * 1000), "timezone": "UTC"})
    conn.request("POST", "/api/time_sync", body, {"Content-Type": "application/json"})
    response = conn.getresponse()
    result = json.loads(response.read())
    require(response.status == (200 if available else 500) and result["ok"] == available and not result["applied"],
            "unexpected time synchronization result")


def verify(root, port):
  page, html = request(port, "/")
  require(page.getheader("x-carrot-asset-status") == "ready" and b"carrotBootstrap" in html, "missing page")
  for path in STATIC:
    response, body = request(port, path)
    require(not response.getheader("Content-Encoding") and body and body == (root / WEB / path[1:]).read_bytes(),
            f"wrong packaged asset {path}")
  require(json.loads(request(port, "/api/settings")[1])["ok"] is True, "settings unavailable")
  vision = json.loads(request(port, "/api/vision_test/status")[1])
  require(vision["status"] == "stopped" and "device" in vision, "unexpected vision state")
  obd = json.loads(request(port, "/api/obd/live")[1])
  require(not obd["running"] and not obd["onroad"] and obd["meta"], "OBD is not idle")


def main():
  parser = argparse.ArgumentParser(description=__doc__)
  parser.add_argument("binary", type=Path)
  parser.add_argument("--interactive", action="store_true", help="keep the isolated server up for a browser until Enter")
  args = parser.parse_args()
  check_host()
  with tempfile.TemporaryDirectory() as temp:
    root = Path(temp) / "image"
    root.mkdir(mode=0o755)
    prepare(root, args.binary.resolve(strict=True))
    web = root / WEB
    drive = web / "js/generated/drive.js"
    with serve(root) as port:
      verify(root, port)
      with absent(root / "usr/share/zoneinfo/UTC"):
        verify_timezone(port, False)
      verify_timezone(port, True)
      if args.interactive:
        print(f"http://127.0.0.1:{port}", flush=True)
        input()
      with absent(web / "index.html"):
        response, _ = request(port, "/", 503)
        require(response.getheader("Retry-After") == "1" and response.getheader("x-carrot-asset-status") == "recovering",
                "missing recovery hint")
      verify(root, port)
      with absent(web / "generated/asset-manifest.json"):
        response, body = request(port, "/")
        require(response.getheader("x-carrot-asset-status") == "degraded" and b"carrotBootstrap" in body, "missing fallback")
      with absent(drive):
        request(port, "/js/generated/drive.js", 404)
      for ext in (".br", ".gz"):
        drive.with_name(drive.name + ext).write_bytes(b"stale")
      verify(root, port)
    with absent(web), serve(root, "web dir not found"):
      pass
    codec = next(root.rglob("libavcodec.so.*"))
    with absent(codec), serve(root, codec.name):
      pass
    with serve(root) as port:
      verify(root, port)
    print("PASS: isolated startup, UI assets, settings, vision, idle OBD, faults and recovery")


if __name__ == "__main__":
  main()
