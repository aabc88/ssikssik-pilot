#!/usr/bin/env bash
# Pinned Jetlink release with N16 and opt-in parked USB Wi-Fi sharing. Build off-device.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
src=${1:?supply an empty build directory}
rev=c4261f1b319141aee654194625a6d95c15c33667
mkdir -p "$src"
[[ -z $(ls -A "$src") ]] || { echo "Build directory is not empty" >&2; exit 1; }
git -C "$src" init -q
git -C "$src" fetch --depth 1 https://github.com/zoompilot/jetlink.git "$rev"
git -C "$src" checkout -q --detach "$rev"
for patch in n16 wifi trt-cache update host-ip noo-v8 trt-progress; do
  git -C "$src" apply --check "$here/$patch.patch"
  git -C "$src" apply "$here/$patch.patch"
done
cp "$here/NooV8.swift" "$here/JetsonAddresses.swift" "$here/USBUpdate.swift" "$here/TrtSpace.swift" "$src/JetlinkKit/Sources/JetlinkServer/"
cp "$here/NooV8Tests.swift" "$here/JetsonAddressesTests.swift" "$here/TrtSpaceTests.swift" "$src/JetlinkKit/Tests/JetlinkServerTests/"
cp "$here/ssikssik_update.py" "$here/ssikssik_wifi.py" "$src/"
cd "$src"
export JETLINK_VERSION=0.11.2-ssikssik-0.9.4c
if [[ ${2:-} == --source-only ]]; then exit 0; fi
curl -fsSL --retry 3 https://raw.githubusercontent.com/ssikssik/ssikssik-jetson/2bfc8edc0db6379c7fb0c9f65b3dc57773bf9e78/install-n16.sh -o usb-install.sh
echo '4e11e96962b51222c3004da32fe05959bc021e71c2782e708d15d6f63b38220d  usb-install.sh' | sha256sum -c -
# The signed-off server digest covers the receiver and the complete opt-in
# installer. Fetch only reviewed sources. No TensorRT artifacts ship in it.
helper_rev=5299378e46ef3a83dfabfaa26cdcb8958a81c4f3
# Keep the published 0.9.2 helper unchanged. Letter builds require a
# matching version check in both the engine preparer and the inference test.
if [[ $JETLINK_VERSION =~ [a-z]$ ]]; then
  helper_rev=5299378e46ef3a83dfabfaa26cdcb8958a81c4f3
fi
git init -q helper-src
git -C helper-src fetch --depth 1 https://github.com/ssikssik/ssikssik-jetson.git "$helper_rev"
git -C helper-src checkout -q --detach "$helper_rev"
mkdir -m 755 noo-v8
for f in auto-helper.sh auto_helper.py check-inference.sh idle-gpu.sh; do
  install -m 644 "helper-src/noo-v8/$f" "noo-v8/$f"
done
chmod 755 noo-v8/*.sh
scripts/build-linux.sh linux-aarch64 server
(cd dist && sha256sum -c "jetlink-server-$JETLINK_VERSION-linux-aarch64.tar.gz.sha256")
# One-time bootstrap accepted by the original n16.4 verifier. The executable
# reads VERSION from its own package. Freeze this artifact after publication.
if [[ $JETLINK_VERSION == 0.10.4-ssikssik-0.5 ]]; then
  JETLINK_VERSION=0.10.4-ssikssik-n16.5 scripts/build-linux.sh linux-aarch64 server
  (cd dist && sha256sum -c jetlink-server-0.10.4-ssikssik-n16.5-linux-aarch64.tar.gz.sha256)
fi
