"""Loopback soak for Rust web + desktop UI on an isolated Linux test machine.

Use tmpfs mounts for /data and /dev/shm, a private IPC namespace, loopback
only, Xvfb and a private session bus. Requires the desktop test dependencies
of ui_transition.py, ffmpeg, aiohttp >= 3.12, psutil and Playwright with Chromium.
Run dbus-run-session -- xvfb-run -a python3 rust/tools/ssikssik_web_soak.py
/path/to/openpilot-ssikssik-server /path/to/openpilot-ui >samples.jsonl

Require exit status zero and a final record with complete=true. The errors
counter counts failed rounds. Browser errors are reported separately.
"""
import argparse
import asyncio
import ctypes
import json
import math
import os
import runpy
import subprocess
import tempfile
import time
from collections import Counter
from contextlib import contextmanager
from datetime import UTC, datetime
from pathlib import Path

import aiohttp
import psutil
from playwright.async_api import async_playwright

from ssikssik_web_offline import ROOT, check_host, copy_assets, require
from ssikssik_web_transition import environment, free_port, running

DATA = Path("/data/media/0/realdata")
REPLAY = "/api/dashcam/replay-source/soak--0"


def log(**values):
  print(json.dumps(values, sort_keys=True), flush=True)


def percentile(values, q):
  return round(sorted(values)[math.ceil(len(values) * q) - 1], 3) if values else None


@contextmanager
def desktop(binary, root, env):
  library = runpy.run_path(str(ROOT / "rust/crates/ui-application/tests/ui_transition.py"))["desktop_library"](root)
  display = ctypes.CDLL(str(library))
  for name in ("DISPLAY", "XAUTHORITY", "DBUS_SESSION_BUS_ADDRESS"):
    if name in os.environ:
      env[name] = os.environ[name]
  env.update(STARTUP_UI_RAYLIB_LIBRARY=str(library), DBUS_SYSTEM_BUS_ADDRESS=env["DBUS_SESSION_BUS_ADDRESS"],
             LIBGL_ALWAYS_SOFTWARE="1", SCALE="0.7", BIG="0", PROFILE_RENDER="0", API_HOST="http://127.0.0.1:1")
  proc = subprocess.Popen([binary, "--source-root", ROOT], env=env, cwd=root,
                          stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
  try:
    for _ in range(150):
      require(proc.poll() is None, "UI startup failed")
      if display.visible_windows() == 1:
        break
      time.sleep(.1)
    else:
      raise TimeoutError("UI window")
    yield proc, display
  finally:
    if proc.poll() is None:
      proc.terminate()
      try:
        proc.wait(timeout=5)
      except subprocess.TimeoutExpired:
        proc.kill()
        proc.wait()


def mock_media(folder):
  folder.mkdir(parents=True)
  movie = folder / "qcamera.mp4"
  subprocess.run(["ffmpeg", "-loglevel", "error", "-f", "lavfi", "-i", "testsrc2=size=640x360:rate=20",
                  "-t", "3", "-c:v", "libx264", "-preset", "ultrafast", "-threads", "2", str(movie)], check=True)
  payload = bytes(range(255, -1, -1)) * 512
  (folder / "rlog").write_bytes(payload)
  return {"video": movie.read_bytes(), "rlog": payload}


async def load(client, page, data, iteration, counts):
  # Alternate complete and ranged reads. Validate every payload, not just its status.
  async def transfer(kind, payload):
    ranged = iteration % 2
    headers = {"Range": "bytes=100-65635"} if ranged else {}
    async with client.get(f"{REPLAY}/{kind}", headers=headers) as reply:
      require(reply.status == (206 if ranged else 200), f"{kind} HTTP {reply.status}")
      if ranged:
        require(reply.headers.get("Content-Range") == f"bytes 100-65635/{len(payload)}", f"{kind} range mismatch")
      require(await reply.read() == (payload[100:65636] if ranged else payload), f"{kind} mismatch")
      counts[kind] += 1

  async def reconnect():
    async with client.ws_connect("/ws/raw/deviceState", timeout=aiohttp.ClientWSTimeout(ws_close=5)) as ws:
      hello = await ws.receive_json(timeout=4)
      require(hello.get("type") == "hello" and hello["service"] == "deviceState", "unexpected WebSocket hello")
    counts["reconnections"] += 1

  # Drain every request before reporting a failed round. Otherwise a sibling
  # can keep running and change the counters during a later round or phase.
  results = await asyncio.gather(reconnect(), *(transfer(name, body) for name, body in data.items()), return_exceptions=True)
  for result in results:
    if isinstance(result, BaseException):
      raise result
  if iteration % 5 == 0:
    for button, view in (("#btnSetting", "#pageSetting"), ("#btnHome", "#pageSsikssik")):
      await page.locator(button).click(timeout=4000)
      await page.locator(view).wait_for(state="visible", timeout=4000)
      counts["page_changes"] += 1


async def measure(phase, duration, processes, display, client, data, page=None):
  start = time.monotonic()
  due = start
  samples = []
  delays = []
  counts = Counter()

  def check_processes():
    for name, proc in processes.items():
      require(proc.is_running() and proc.status() != psutil.STATUS_ZOMBIE, f"{name} exited")

  check_processes()
  for process in processes.values():
    process.cpu_percent()
  while time.monotonic() < start + duration:
    try:
      if page:
        await load(client, page, data, counts["attempts"], counts)
      tick = time.monotonic()
      async with client.get("/api/vision_test/status") as reply:
        require(reply.status == 200 and (await reply.json())["status"] == "stopped", "vision status error")
      delays.append((time.monotonic() - tick) * 1000)
    except Exception as exc:
      counts["errors"] += 1
      if counts["errors"] <= 3:
        log(phase=phase, error=str(exc)[:180])
      if counts["errors"] >= 10:
        raise
    counts["attempts"] += 1
    await asyncio.sleep(max(0, 1 - (time.monotonic() - due)))
    due = time.monotonic()
    check_processes()
    if counts["attempts"] % 10 == 0 or due >= start + duration:
      require(display.visible_windows() == 1, "lost or duplicate desktop window")
      row = {key: {"cpu": proc.cpu_percent(), "rss_kib": proc.memory_info().rss // 1024, "fd": proc.num_fds()}
             for key, proc in processes.items()}
      samples.append(row)
      log(sample=phase, elapsed=round(due - start, 2), processes=row, counts=dict(counts),
          recent_p95_ms=percentile(delays[-10:], .95))
  log(phase=phase, seconds=round(time.monotonic() - start, 2), counts=dict(counts),
      p50_ms=percentile(delays, .50), p95_ms=percentile(delays, .95), max_ms=percentile(delays, 1),
      resources={key: {field: [samples[0][key][field], percentile([s[key][field] for s in samples], .5),
                               max(s[key][field] for s in samples), samples[-1][key][field]]
                       for field in ("cpu", "rss_kib", "fd")} for key in processes})
  return counts["errors"]


async def run(args, port, data, server, ui, display):
  url = f"http://127.0.0.1:{port}"
  processes = {"web": psutil.Process(server.pid), "ui": psutil.Process(ui.pid)}
  timeout = aiohttp.ClientTimeout(total=8)
  browser_errors = Counter()
  async with aiohttp.ClientSession(url, timeout=timeout) as client:
    async with client.get(REPLAY) as meta:
      require(meta.status == 200, "missing mock segment")
    errors = await measure("baseline", args.rest, processes, display, client, data)
    async with async_playwright() as pw:
      browser = await pw.chromium.launch(headless=True, args=["--disable-background-networking"])
      try:
        page = await browser.new_page(timezone_id="UTC")
        page.on("pageerror", lambda _: browser_errors.update(["javascript"]))
        page.on("crash", lambda _: browser_errors.update(["crash"]))
        page.on("requestfailed", lambda r: browser_errors.update([r.failure or "requestfailed"]))
        page.on("response", lambda r: browser_errors.update([str(r.status)]) if r.status >= 400 else None)
        await page.goto(url, wait_until="domcontentloaded")
        await page.locator("#pageSsikssik").wait_for(state="visible")
        errors += await measure("load", args.seconds, processes, display, client, data, page)
      finally:
        await browser.close()
  # Drop both pooled media connections. Reusing them for periodic status
  # queries would keep an extra server socket open throughout recovery.
  async with aiohttp.ClientSession(url, timeout=timeout) as client:
    errors += await measure("recovery", args.rest, processes, display, client, data)
  return errors, dict(browser_errors)


def main():
  parser = argparse.ArgumentParser(description=__doc__)
  parser.add_argument("server", type=Path)
  parser.add_argument("ui", type=Path)
  parser.add_argument("--seconds", type=int, default=7200)
  parser.add_argument("--rest", type=int, default=60, help="seconds each for baseline and recovery")
  args = parser.parse_args()
  check_host()
  require(min(args.seconds, args.rest) > 0, "positive durations required")
  tmpfs = {line.split()[1] for line in Path("/proc/mounts").read_text().splitlines() if line.split()[2] == "tmpfs"}
  require({"/data", "/dev/shm"} <= tmpfs and not DATA.exists(), "fresh private tmpfs required")
  require(bool(os.environ.get("DBUS_SESSION_BUS_ADDRESS")), "private D-Bus required")
  # The web process sees a matching regular file, as on AGNOS.
  Path("/data/etc").mkdir()
  Path("/data/etc/localtime").write_bytes(Path("/usr/share/zoneinfo/UTC").read_bytes())
  data = mock_media(DATA / "soak--0")
  with tempfile.TemporaryDirectory(prefix="rust-probe-soak-") as temp:
    root = Path(temp)
    env = environment(root)
    copy_assets(root)
    ipc = Path("/dev/shm") / f"msgq_{root.name}"
    ipc.mkdir()
    port = free_port()
    argv = [args.server.resolve(strict=True), "--host", "127.0.0.1", "--port", str(port)]
    log(start=datetime.now(UTC).timestamp(), durations=[args.rest, args.seconds, args.rest], sizes={k: len(v) for k, v in data.items()})
    try:
      with running(argv, env, port) as server, desktop(args.ui.resolve(strict=True), root, env.copy()) as (ui, display):
        errors, browser_errors = asyncio.run(run(args, port, data, server, ui, display))
        require(server.poll() is None and ui.poll() is None, "process exited before shutdown")
    except Exception as exc:
      log(complete=False, error=str(exc)[:180])
      raise
    passed = not errors and not browser_errors
    log(complete=passed, restarts=0, errors=errors, browser_errors=browser_errors)
    require(passed, "unexpected errors during soak")


if __name__ == "__main__":
  main()
