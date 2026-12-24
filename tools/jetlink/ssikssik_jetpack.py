"""Jetson side of the comma's JetPack 7.2.2 button.

The comma can only ask for this one fixed upgrade and read its state. Packages
come from the apt sources already configured on the Jetson, and the matching
server from the same authenticated release metadata as install-n16.sh.

A dedicated systemd unit owns the work, so neither USB nor a server restart can
interrupt dpkg. The phase is on disk: after a power loss the unit continues.
"""
import contextlib
import fcntl
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import signal
import subprocess
import sys
import time
import urllib.error
import urllib.request

SOURCE_L4T = "39.2.1"
TARGET_L4T = "39.2.2"
TENSORRT = "11.4.1.31"
TRT_PACKAGES = ("libnvinfer11", "libnvinfer-plugin11", "libnvonnxparsers11")
# Named only when installed. Otherwise apt may drop them instead of upgrading.
JETPACK_PACKAGES = ("nvidia-jetpack", "nvidia-jetpack-runtime", "nvidia-jetpack-dev")
INSTALLER = "https://raw.githubusercontent.com/ssikssik/ssikssik-jetson/main/install-n16.sh"
RELEASES = "https://github.com/ssikssik/ssikssik-jetson/releases/download"
STATE_DIR = Path("/var/lib/ssikssik-jetpack")
RUN_DIR = Path("/run/ssikssik-jetpack")
UNIT = "ssikssik-jetpack.service"
UNIT_PATH = Path("/etc/systemd/system") / UNIT
AWAKE_LOCK = Path("/run/jetlink-awake.lock")
BOARD = Path("/etc/nv_boot_control.conf")
BOOT_ID = Path("/proc/sys/kernel/random/boot_id")
SERVER_UNIT = "jetlink-server.service"
# Every phase before "install" leaves the installed system untouched.
ACTIVE = ("check", "download", "ready", "install", "reboot", "finish")
LEASE = 15
RESERVE = 2 << 30
MAX_SERVER = 64 << 20
APT_ENV = {"PATH": "/usr/sbin:/usr/bin:/sbin:/bin", "LC_ALL": "C.UTF-8", "HOME": "/root", "DEBIAN_FRONTEND": "noninteractive",
           # Restarting jetlink-server here would load half of the new driver.
           "NEEDRESTART_SUSPEND": "1", "NEEDRESTART_MODE": "l"}
# A plan that removes anything stops before it starts.
APT = ("apt-get", "-y", "--no-remove", "-o", "DPkg::Lock::Timeout=600", "-o", "Dpkg::Options::=--force-confdef",
       "-o", "Dpkg::Options::=--force-confold")
UNIT_TEXT = f"""[Unit]
Description=JetPack {TARGET_L4T} upgrade requested on the comma
After=local-fs.target {SERVER_UNIT} nvpmodel.service

[Service]
Type=exec
ExecStart=/usr/bin/python3 -I -B -u {STATE_DIR}/ssikssik_jetpack.py run
KillMode=mixed
TimeoutStopSec=45min
Nice=10
UMask=0022

[Install]
WantedBy=multi-user.target
"""


class Stop(Exception):
  """A reason the comma can show. Never carries a path, URL or package name."""


def log(message):
  print(message, file=sys.stderr, flush=True)


def write(path, text):
  path.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
  tmp = path.with_name(f".{path.name}.tmp")
  with tmp.open("w") as out:
    out.write(text)
    out.flush()
    os.fsync(out.fileno())
  os.replace(tmp, path)
  folder = os.open(path.parent, os.O_RDONLY)
  try:
    os.fsync(folder)
  finally:
    os.close(folder)


def load():
  try:
    state = json.loads((STATE_DIR / "state.json").read_text())
    return state if isinstance(state, dict) else {}
  except (OSError, ValueError):
    return {}


def save(phase, **extra):
  write(STATE_DIR / "state.json", json.dumps({"phase": phase, **extra}))
  progress(0)
  log(f"phase: {phase} {extra or ''}")


def progress(permille):
  RUN_DIR.mkdir(mode=0o700, exist_ok=True)
  (RUN_DIR / "progress").write_text(str(permille))


def package_version(name):
  result = subprocess.run(["dpkg-query", "-W", "-f=${db:Status-Status} ${Version}", name], capture_output=True, text=True, timeout=20)
  status, _, version = result.stdout.partition(" ")
  return version if result.returncode == 0 and status == "installed" else ""


def status():
  """`jetpack <L4T> <phase> <permille> <reason>`, for the comma."""
  state = load()
  phase = state.get("phase", "idle")
  try:
    done = min(1000, max(0, int((RUN_DIR / "progress").read_text())))
  except (OSError, ValueError):
    done = 0
  l4t = re.match(r"[0-9]+(?:\.[0-9]+){2}", package_version("nvidia-l4t-core"))
  return f"jetpack {l4t[0] if l4t else '-'} {phase} {done} {state.get('error') or '-'}"


def touch_lease():
  RUN_DIR.mkdir(mode=0o700, exist_ok=True)
  (RUN_DIR / "parked").write_text(str(time.monotonic()))


def begin():
  """Install the unit and return. A second request never restarts the work."""
  touch_lease()
  if load().get("phase") in ACTIVE and unit_active():
    return
  # The server directory can change during the upgrade. Run a private copy.
  write(STATE_DIR / "ssikssik_jetpack.py", Path(__file__).read_text())
  save("check")
  UNIT_PATH.write_text(UNIT_TEXT)
  for args in (("daemon-reload",), ("enable", UNIT), ("start", "--no-block", UNIT)):
    subprocess.run(["systemctl", *args], check=True, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, timeout=30)


def unit_active(unit=UNIT):
  return subprocess.run(["systemctl", "is-active", "--quiet", unit], timeout=20).returncode == 0


def parked():
  """The comma polls only in Park. Without a server no car can be using us."""
  try:
    if 0 <= time.monotonic() - float((RUN_DIR / "parked").read_text()) < LEASE:
      return True
  except (OSError, ValueError):
    pass
  return not unit_active(SERVER_UNIT)


@contextlib.contextmanager
def awake():
  """The same lock that keeps Jetlink from suspending a busy Jetson."""
  with open(os.open(AWAKE_LOCK, os.O_CREAT | os.O_RDWR | os.O_CLOEXEC, 0o644), "r+") as lock:
    fcntl.flock(lock, fcntl.LOCK_SH)
    yield


def wait_parked():
  while not parked():
    time.sleep(2)


def capture(*args, timeout=600):
  return subprocess.run(args, env=APT_ENV, stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=timeout)


def run_apt(args, kind):
  """Run apt and publish its own percentage. `kind` is dlstatus or pmstatus."""
  source, sink = os.pipe()
  try:
    child = subprocess.Popen([args[0], "-o", f"APT::Status-Fd={sink}", *args[1:]], env=APT_ENV, stdin=subprocess.DEVNULL,
                             stdout=sys.stderr, stderr=sys.stderr, pass_fds=(sink,))
  finally:
    os.close(sink)
  with os.fdopen(source, errors="replace") as lines, child:
    for line in lines:
      field = line.split(":")
      if field[0] == kind and len(field) > 2:
        with contextlib.suppress(ValueError):
          progress(min(1000, max(0, int(float(field[2]) * 10))))
  return child.returncode == 0


def size(text):
  units = {"B": 1, "kB": 10**3, "MB": 10**6, "GB": 10**9}
  value, unit = text.split()
  return int(float(value.replace(",", "")) * units[unit])


def upgrade(*options, apt=APT):
  return (*apt, *options, "dist-upgrade", *TRT_PACKAGES, *(name for name in JETPACK_PACKAGES if package_version(name)))


def check_plan(text):
  """Accept only an upgrade to the exact releases our server was built for."""
  plan = dict(re.findall(r"^Inst (\S+) (?:\[[^\]]*\] )?\((\S+)", text, re.M))
  if re.search(r"^Remv ", text, re.M):
    log("refused, packages would be removed: " + " ".join(re.findall(r"^Remv (\S+)", text, re.M)))
    raise Stop("plan")
  for name, wanted in (("nvidia-l4t-core", TARGET_L4T + "-"), *((name, TENSORRT + "-") for name in TRT_PACKAGES)):
    version = plan.get(name) or package_version(name)
    if not version.startswith(wanted):
      log(f"refused, {name} would be {version or 'missing'}")
      raise Stop("version")


def needed_space(text):
  need = re.search(r"^Need to get (?:([\d.,]+ [kMG]?B)/)?([\d.,]+ [kMG]?B) of archives", text, re.M)
  extra = re.search(r"^After this operation, ([\d.,]+ [kMG]?B) of additional disk space", text, re.M)
  return (size(need[1] or need[2]) if need else 0) + (size(extra[1]) if extra else 0) + RESERVE


def check():
  if os.uname().machine != "aarch64" or not re.search(r"^TNSPEC\s.*3767-", BOARD.read_text() if BOARD.is_file() else "", re.M):
    raise Stop("board")
  if not package_version("nvidia-l4t-core").startswith((SOURCE_L4T + "-", TARGET_L4T + "-")):
    raise Stop("version")
  # Finish anything an earlier interruption left behind before planning.
  if capture("dpkg", "--audit").stdout.strip() and capture("dpkg", "--configure", "-a", timeout=1800).returncode:
    raise Stop("packages")
  # apt only warns about stale lists. Tell "no internet" from "no such release".
  fetch(INSTALLER, 1 << 20)
  if not run_apt(("apt-get", "-o", "DPkg::Lock::Timeout=600", "-o", "Acquire::Retries=3", "update"), "dlstatus"):
    raise Stop("network")
  plan = capture(*upgrade("-s"))
  # A refused removal is an error too. Ask again without the guard for the log.
  if plan.returncode:
    detail = capture(*upgrade("-s", apt=("apt-get",)))
    log(plan.stderr.strip())
    check_plan(detail.stdout)
    raise Stop("plan")
  check_plan(plan.stdout)
  # An "Assume-Yes" in apt.conf beats --assume-no, so switch it off too.
  summary = capture(*upgrade("-o", "APT::Get::Assume-Yes=false", "--assume-no", "--download-only", apt=("apt-get",))).stdout
  if shutil.disk_usage("/").free < needed_space(summary):
    raise Stop("space")


def fetch(url, limit):
  request = urllib.request.Request(url, headers={"User-Agent": "ssikssik-jetpack"})
  try:
    with urllib.request.urlopen(request, timeout=30) as response:
      if not response.url.startswith("https://"):
        raise Stop("network")
      data = bytearray()
      while block := response.read(1 << 20):
        data += block
        if len(data) > limit:
          raise Stop("server")
      return bytes(data)
  except (OSError, urllib.error.URLError) as error:
    log(f"download failed: {error}")
    raise Stop("network") from error


def download_server():
  """Keep the matching server ready: the network may be gone after the reboot."""
  script = fetch(INSTALLER, 1 << 20)
  text = script.decode()
  version = re.findall(r"^readonly trt11_version=([0-9.]+-ssikssik-0\.[0-9.]+[a-z]?)$", text, re.M)
  digest = re.findall(r"^readonly trt11_sha256=([0-9a-f]{64})$", text, re.M)
  if len(version) != 1 or len(digest) != 1:
    raise Stop("server")
  name = f"jetlink-server-{version[0]}-linux-aarch64-trt11.tar.gz"
  bundle = fetch(f"{RELEASES}/v{version[0]}/{name}", MAX_SERVER)
  if hashlib.sha256(bundle).hexdigest() != digest[0]:
    raise Stop("server")
  folder = STATE_DIR / "server"
  shutil.rmtree(folder, ignore_errors=True)
  folder.mkdir(mode=0o700, parents=True)
  (folder / name).write_bytes(bundle)
  (folder / f"{name}.sha256").write_text(f"{digest[0]}  {name}\n")
  (folder / "install-n16.sh").write_bytes(script)
  os.sync()


def install():
  # Shutting down waits for dpkg instead of killing it. Children inherit this.
  previous = signal.signal(signal.SIGTERM, signal.SIG_IGN)
  try:
    install_packages()
  finally:
    signal.signal(signal.SIGTERM, previous)


def install_packages():
  for attempt in range(3):
    if attempt:
      log("retrying the package installation")
      capture("dpkg", "--force-confdef", "--force-confold", "--configure", "-a", timeout=3600)
      run_apt((*APT, "-f", "install"), "pmstatus")
    if run_apt(upgrade(), "pmstatus") and not capture("dpkg", "--audit").stdout.strip():
      if package_version("nvidia-l4t-core").startswith(TARGET_L4T + "-") and \
         all(package_version(name).startswith(TENSORRT + "-") for name in TRT_PACKAGES):
        return
  raise Stop("install")


def finish():
  """After the reboot. The installer restores the previous server if it fails."""
  folder = STATE_DIR / "server"
  for attempt in range(3):
    if attempt:
      time.sleep(30)
    if subprocess.run(["/bin/bash", folder / "install-n16.sh", "--parked", "--offline", folder], env=APT_ENV,
                      stdin=subprocess.DEVNULL, stdout=sys.stderr, stderr=sys.stderr, timeout=600).returncode == 0:
      return
  raise Stop("server")


def close(phase, **extra):
  save(phase, **extra)
  subprocess.run(["systemctl", "disable", UNIT], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=30)
  if phase == "done":
    shutil.rmtree(STATE_DIR / "server", ignore_errors=True)
    capture("apt-get", "clean")


def run():
  state = load()
  phase = state.get("phase")
  if phase not in ACTIVE:
    return
  boot = BOOT_ID.read_text().strip()
  try:
    if phase in ("reboot", "finish"):
      if phase == "reboot" and state.get("boot") == boot:
        wait_parked()
        subprocess.run(["systemctl", "reboot"], check=True)
        return
      with awake():
        save("finish")
        finish()
      close("done")
      return
    if phase == "install":
      # Half-installed packages cannot wait for a comma.
      with awake():
        install()
    else:
      with awake():
        save("check")
        check()
        save("download")
        download_server()
        if not run_apt(upgrade("--download-only"), "dlstatus"):
          raise Stop("network")
      save("ready")
      wait_parked()
      with awake():
        save("install")
        install()
    save("reboot", boot=boot)
    os.sync()
    # Let the comma read the phase once before the link drops.
    time.sleep(6)
    wait_parked()
    subprocess.run(["systemctl", "reboot"], check=True)
  except Stop as reason:
    close("failed", error=str(reason))
  except Exception as error:
    log(f"unexpected: {error!r}")
    close("failed", error="install" if load().get("phase") == "install" else "internal")


if __name__ == "__main__":
  os.umask(0o022)
  if os.geteuid() != 0 or sys.argv[1:] not in (["run"], ["status"], ["start"]):
    sys.exit("usage: ssikssik_jetpack.py run|status|start (as root)")
  if sys.argv[1] == "run":
    run()
  else:
    # The comma sends these only while it is parked.
    begin() if sys.argv[1] == "start" else touch_lease()
    print(status(), flush=True)
