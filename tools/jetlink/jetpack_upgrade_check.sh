#!/usr/bin/env bash
# CI only: turn a disposable ARM64 Ubuntu 24.04 VM into the package state of a
# JetPack 7.2.1 Jetson and let the real helper upgrade it.
set -euo pipefail
[[ ${GITHUB_ACTIONS:-} == true && $EUID == 0 ]] || { echo 'CI only' >&2; exit 1; }
here=$(cd "$(dirname "$0")" && pwd)
export DEBIAN_FRONTEND=noninteractive NEEDRESTART_SUSPEND=1
curl -fsSL https://repo.download.nvidia.com/jetson/jetson-ota-public.asc -o /etc/apt/trusted.gpg.d/jetson-ota-public.asc
printf 'deb https://repo.download.nvidia.com/jetson/%s r39.2 main\n' common som ffmpeg > /etc/apt/sources.list.d/nvidia-l4t-apt-source.list
# The packages refuse to touch firmware when no Jetson is present.
mkdir -p /opt/nvidia/l4t-packages
touch /opt/nvidia/l4t-packages/.nv-l4t-disable-boot-fw-update-in-preinstall
printf 'TNSPEC 3767-300-0001-M.1-1-1-jetson-orin-nano-devkit-super-nvme0n1p1\nTEGRA_CHIPID 0x23\nTEGRA_OTA_BOOT_DEVICE /dev/mtdblock0\n' > /etc/nv_boot_control.conf
# Pin every NVIDIA package to the version that JetPack 7.2.1 asks for.
for r in common som ffmpeg; do curl -fsSL "https://repo.download.nvidia.com/jetson/$r/dists/r39.2/main/binary-arm64/Packages.gz" | gunzip; echo; done > /tmp/nvidia-packages
python3 - > /etc/apt/preferences.d/jetpack.pref <<'P'
import re
found = {}
for block in open("/tmp/nvidia-packages").read().split("\n\n"):
  field = dict(line.split(": ", 1) for line in block.splitlines() if re.match(r"[\w-]+: ", line))
  if field:
    found[field["Package"], field["Version"]] = field.get("Pre-Depends", "") + ", " + field.get("Depends", "")
todo = [key for key in found if re.search(r"(^|-)(39\.2\.1|7\.2\.1)-", key[1])]
pins = {}
while todo:
  name, version = todo.pop()
  if name not in pins and (name, version) in found:
    pins[name] = version
    todo += re.findall(r"([\w.+-]+) \(= ([^)]+)\)", found[name, version])
for name, version in sorted(pins.items()):
  print(f"Package: {name}\nPin: version {version}\nPin-Priority: 1001\n")
P
apt-get -qq update
packages=(nvidia-l4t-core nvidia-l4t-init nvidia-l4t-init-nvgpu nvidia-l4t-cuda nvidia-l4t-cuda-nvgpu nvidia-l4t-3d-core nvidia-l4t-nvpmodel
          nvidia-l4t-tools nvidia-l4t-configs nvidia-l4t-firmware nvidia-l4t-firmware-nvgpu nvidia-l4t-multimedia-nvgpu nvidia-l4t-nvfancontrol)
packages+=(libnvinfer10 libnvinfer-plugin10 libnvonnxparsers10)
if [[ $1 == full ]]; then
  packages+=(nvidia-l4t-kernel nvidia-l4t-kernel-dtbs nvidia-l4t-kernel-oot-modules nvidia-l4t-kernel-nvgpu nvidia-l4t-display-kernel nvidia-l4t-bootloader nvidia-l4t-initrd
             nvidia-l4t-usb-service nvidia-jetpack-runtime=7.2.1-b49)
fi
apt-get -y --no-install-recommends install "${packages[@]}" > /tmp/seed.log 2>&1 || { tail -60 /tmp/seed.log; exit 1; }
dpkg -l | awk '/nvidia-l4t|nvinfer|nvonnx|cuda|tensorrt/ {print $1, $2, $3}'
[[ $(dpkg-query -W -f='${Version}' nvidia-l4t-core) == 39.2.1-* ]]
apt-get clean
rm /etc/apt/preferences.d/jetpack.pref
# The same preference that nvidia-l4t-apt-source ships. Ubuntu has a newer "nvidia-cudnn".
printf 'Package: *\nPin: origin "*.nvidia.com"\nPin-Priority: 600\n' > /etc/apt/preferences.d/nvidia-repo-pin

# The real helper, without the reboot, the server and the systemd unit.
cat > /tmp/drive.py <<'P'
import sys, time
sys.path.insert(0, sys.argv[1])
import ssikssik_jetpack as j
space = j.needed_space
j.needed_space = lambda text: print("SPACE", space(text) // 10**6, "MB", [line for line in text.splitlines() if line.startswith(("Need", "After"))], flush=True) or space(text)
j.touch_lease()
for step in (j.check, j.download_server, lambda: j.run_apt(j.upgrade("--download-only"), "dlstatus") or sys.exit("download"), j.install):
  start = time.monotonic()
  if step is j.install: print("NEEDS", j.subprocess.run(["df", "-h", "/"], capture_output=True, text=True).stdout, flush=True)
  step()
  print("STEP OK", round(time.monotonic() - start), j.status(), flush=True)
P
LC_ALL=C apt-get -qq update
LC_ALL=C apt-get -s -o APT::Get::Assume-Yes=false dist-upgrade libnvinfer11 libnvinfer-plugin11 libnvonnxparsers11 > /tmp/plan
grep -E '^Remv|upgraded,' /tmp/plan
[[ $(dpkg-query -W -f='${Version}' nvidia-l4t-core) == 39.2.1-* ]]
df -h /
python3 -B /tmp/drive.py "$here"
dpkg --audit
dpkg -l | awk '/nvidia-l4t|nvinfer|nvonnx|cuda|tensorrt/ {print $1, $2, $3}'
df -h /
