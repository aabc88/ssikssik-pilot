"""Opt-in C4 service bundles. Driving model and control processes stay on their existing paths."""
import hashlib
import os
import platform
import sys
from pathlib import Path

from openpilot.common.basedir import BASEDIR
from openpilot.system.manager.rust_offline import OFFLINE
from openpilot.selfdrive.ssikssik.bluetooth.support import c4_variant

SERVICES = {
  "logmessaged": "openpilot-logmessaged",
  "proclogd": "openpilot-proclogd-runtime",
  "statsd": "statsd-rs",
}
POSE = {
  "sensord": "openpilot-sensord",
  "locationd": "openpilot-locationd",
}
ESTIMATORS = {
  **POSE,
  "calibrationd": "openpilot-calibrationd",
  "paramsd": "openpilot-paramsd",
  "lagd": "openpilot-lagd",
}
SENSORS = {
  **ESTIMATORS,
  "qcomgpsd": "openpilot-qcomgpsd",
  "ubloxd": "openpilot-ubloxd",
  "pigeond": "openpilot-pigeond",
}
SUPPORT = {
  "journald": "journald-rs",
  "feedbackd": "openpilot-feedbackd",
  "micd": "openpilot-micd",
  "timed": "openpilot-timed",
  "deleter": "openpilot-deleter",
  "cweb_push": "openpilot-cweb-push",
  "tombstoned": "openpilot-tombstoned",
  "pigeond": "openpilot-pigeond",
}
# Only accept an independently tested set with the pinned decoder and matching schema.
SUPPORT_MANIFEST_SHA256 = "e5cfcb6bd1947f275691146a05cdc78e14c5e717d41b76ae0dd5fe98827c2964"
GUIDANCE = {"navd": "openpilot-navd", "soundd": "openpilot-soundd"}
GUIDANCE_MANIFEST_SHA256 = "59d8a37aaf7fa982dcd56e21aa0fbd2bc66d6a7013cb2c9c616b3a8905468ffe"
# Each optional process has a separate receipt. Keep model files in the checkout,
# and limit the executable's $ORIGIN/lib search path to the three packaged libraries.
OPENCV = ("libopencv_dnn.so.413", "libopencv_imgproc.so.413", "libopencv_core.so.413")
PERIPHERALS = {
  "obd": ({"obdd": "ssikssik-obdd"}, "efad9132ce3fac53aabe4bd85007f50ab79750ca608f8aeb3c766eb3cc324bdb", ()),
  "ccnc": ({"ccnc_lane_type": "ssikssik-ccnc-lane-type"}, "bc494e805c531b095c8e64b7f594e1913e02292fc8f6eac9459adf6b6c0006f3", (
    "openpilot/selfdrive/ssikssik/lane_type/assets/lane_strip_v4.onnx",
    "openpilot/selfdrive/ssikssik/lane_type/assets/lane_strip_v4.json",
  )),
  "xiaoge": ({"xiaoge_data": "openpilot-xiaoge"}, "9e0c11c5511bcfb98023fe77cc1a6d21fa5f5e19768e820cdef75e459fe696d9", (
    "openpilot/selfdrive/ssikssik/xiaoge/assets/lane.onnx",
    "openpilot/selfdrive/ssikssik/xiaoge/assets/v_asm_model.onnx",
    "openpilot/selfdrive/ssikssik/xiaoge/v_asm_web.html",
  )),
}
PROFILES = {"1": {}, "pose": POSE, "estimators": ESTIMATORS, "sensors": SENSORS}
# The decoder alone does not take ownership of the GPS receiver.
UBLOX_DECODER_SHA256 = "5a01f62607b3b86db1805045f9cfbbc82e0301ea3057c06bb77bf9091898f24c"
# Release pins for the path-normalized Git builds. Do not accept a newly
# compiled decoder against another version of the vehicle messages.
# NOTE: Checkout schema drifted to 890dc5a8310ce9acd3f2ed31d65ed1fcf068f698dc5e133fd83156374398ce7b
# (after #114). Keep C4_APPLY_SCHEMA pinned to 44aff85e... so existing mixed-31
# prebuilt binaries are never paired with an incompatible schema. Mixed-31
# requires newly built and pinned binaries matching 890dc5a8... to be published.
C4_TIMING_SCHEMA = "82edae91d916e780c8521719fd6216a1e7a7a5f10cc8dc672d05270fdeeb7c92"
C4_PREV_APPLY_SCHEMA = "6185ef3fb9ef5bafa4c46b04280e15eaaa1ec86b176f76b58d73f8cf887881ff"
C4_APPLY_SCHEMA = "44aff85e7601543ccb8275a11d37486396b4ce948909ac8953b6f146c4e25352"
PULL_RELEASES = {
  C4_APPLY_SCHEMA: (
    "ff4f882fcf0748173a5571398864ff1af23828c269ac2810620cf11d59a22155",
    "609ac9bfc773a4b7ebe542715260fe5d2a73f43f4beb8c8d095fe84cda5d90fd",
    "46260c1953abc1afc9f8f33aa7be12a1daee0a4f31264fe2748af2fbc7c2ce36",
  ),
  C4_PREV_APPLY_SCHEMA: (
    "ab75917fdb2857d153f6020bc27053026cfd61f3cf31024b7b862130fe742024",
    "35dc292dca551e413fdbd7319cb6e2129a6d131d285e3862b0265bffbbc3669d",
    "87e5e0c283428a660e6030358ba4c76dddf03d121a7665d8520fa5fe04b0c6a0",
  ),
  C4_TIMING_SCHEMA: (
    "f0a9587252b4f140e12a6c6bf906bf02c4e1555a4694f5e19e2e940b9c0a5b1b",
    "834c8f7a8b45c51332a53ec30144f1cca050adf98b68a0585b50f9798da5042d",
    "2796563404c5d7c16feb4b034a8cab10c8518306f7be1cff250994fa23e01396",
  ),
  "03d56a8a2c20b3366da1421d17ed34082fd2339a0112fdac4a1fd7ebc339571d": (
    "139ba8447c73943ac6b3d625b04c6ac033a86b34a9093461b421ed75da35c9c3",
    "3c71f38f598c80e02e438ed764e1a179f549b48278642a2429602b8499e63e73",
    "7a1b8c2051f6870cf9d80e949e6bead0982951654e4b3baa2059e9bca2ff900c",
  ),
}
# Optional bundles use the same schema as their verified base, with independent receipts.
PULL_ADDONS = {
  C4_APPLY_SCHEMA: {
    "obd": "d2b485258249ee2a9961774531a17f18e0f4eb895d3914f6d690c38bd7cf11b0",
    "ccnc": "a6c43c1239881a9d921734ebad937a3443989aa9571e3d7a3a7c3d0167577d35",
    "xiaoge": "ae62da4102ea6de7c7dfff9763c8fafcb180ea07d5f2a2d5ec8df7694860a2fc",
    "receiver": "0c7b28f6b96d463bae146b34d6bbb816628c3ab74969778c74a6d9ab6656b75a",
    "buttons": "1558b0b03e52834c0060ad7ab68a5f0e05c6d3c6924049578177a43f32e053aa",
    "ipc": "39cb7d2968571a5d1ac4255c803c3deed95516666f37d64f021cb7b41ab04346",
    "recording": "011dd507bc8fc8c41b20a6f4b858f047753f608b98b7011c218eb939c0fcb2a3",
    "webrtc": "bc1602a94826ed586556b8acaef0f9134e5cbf45e285c213ab616a59f8180817",
    "webcam": "b0753c3ba987213b77c3ec8ebc2591a689617ffc6cec1ba7c90119d149dbb823",
  },
  C4_PREV_APPLY_SCHEMA: {
    "obd": "b59109ff5d45888ea4c3d1f851c7aad810f076fe723a13fd16346918cb5037bb",
    "ccnc": "91c8be7645c7208c84cb49f83bde8e620e199b6e3c04fa687a368e89678a68f2",
    "xiaoge": "cefb32f14bccc996165493475943a4d85d69452ab219c73128d0c1d84db48177",
    "receiver": "d4c3f33217b1536ca1b7cdd60da4d2daa68db3044b6fb4663071e8b67fc48f33",
    "buttons": "d5b6cc97af8a94cc0707ebf47069d54ca5d31388b2200db3df544dcf761e45e8",
    "ipc": "8c9b00ce7bdb3f28282daed954cc9c6e53dcf301b2ab102753e5a879e0d05c4f",
    "recording": "887a3f8e43c3a2c91b9cd704b8172981f5bef7a03f249ed99743aedecd980d07",
    "webrtc": "0aed10c75e2ca34e9a89006203f36fae3a0f048f844526f7b02ecd459f6fbdab",
    "webcam": "9048017d7f6ccfd59602923c49c4557e794773c93b41fcf5d88d752e733bb7ca",
  },
  C4_TIMING_SCHEMA: {
    "obd": "fd5ff5d5b2e481945147e97731f6eb845ee3116b2ebd09207b0eb3554fd0dc00",
    "ccnc": "d757ed6ca4c231b242e8e52e4f59818ac7a5ee4190d06108a8cccf08ada4292a",
    "xiaoge": "0e51d54ebdd953b7c0dc054d4970028a9aef9b9b234e2d2beaa4f1fb79a968cf",
    "receiver": "7b5cde661812b8aff599ad6c8663a71670e34922305516853be501085fd4949e",
    "buttons": "0291359c16c65bfc351507a538d8cb6a0b37a881469ecde58fb1355293aae476",
    "ipc": "7ae63480abeb363e9c330a9e4b92b5a42c57b9e3259f6e490be3fe950cd016f0",
    "recording": "5e04424a36d569b1f17881668e2e480fcb0120e5dcdf0b051846b5c2f098a18c",
    "webrtc": "7a0a7a2a6b5288e7cfed042df16c9ba828fa4caefcf9dbac70cd6470d3081426",
    "webcam": "233bbbe74dccf9b9ce10d463bfce06a152f12d19c580222618afd265faf61d7b",
  },
}
UBLOX_SCHEMA_HASHES = frozenset({
  *PULL_RELEASES,
  "b2e4114dd81aeab76db5c136b0944730abca831b0cd2828498dac6a5874875f3",
  "f2233758a19f9da171a9a288d678a1c4fada113f66d23bdfb6d4c2b0ae94cf22",
})
# Optional SHA-256-pinned prebuilt ARM64 mixed-31 binary archives for C4 pull updates.
# Keyed by schema hash -> (source_head, release_tag, asset_name, archive_sha256).
# Extracted binaries still pass full manifest, pin, ELF, and ldd -r verification.
PULL_PREBUILT_BASE_URL = "https://github.com/ssikssik/ssikssik-pilot/releases/download"
PULL_PREBUILT = {
  C4_APPLY_SCHEMA: (
    "20a1fdd4456e66aadad0e25203cda1311f55a59b",
    "rust-mixed-c4-20a1fdd445",
    "ssikssik-rust-mixed31-20a1fdd445-linux-aarch64.tar.zst",
    "62a2fa46a1d611f1037c7c4a3566dcbb7c26a37dc576a9bdfe10f41d061c522d",
  ),
}
CHILD = "openpilot-process-child"
SCHEMAS = ("openpilot/cereal/log.capnp", "openpilot/cereal/custom.capnp", "openpilot/cereal/deprecated.capnp",
           "opendbc_repo/opendbc/car/car.capnp", "openpilot/cereal/services.py")


def _verified_decoder(path: Path, expected: str) -> bool:
  try:
    if path.is_symlink() or not path.is_file() or not os.access(path, os.X_OK):
      return False
    with path.open("rb") as stream:
      return hashlib.file_digest(stream, "sha256").hexdigest() == expected
  except OSError:
    return False


def _verified_bundle(root: Path, relative_dir: str, services: dict[str, str],
                     pin: str | None = None, assets: tuple[str, ...] = (),
                     libraries: tuple[str, ...] = ()) -> tuple[dict[str, str], str] | None:
  directory = root / relative_dir
  manifest = directory / "ssikssik-services.sha256"
  commands = {name: f"{relative_dir}/{binary}" for name, binary in services.items()}
  executables = list(commands.values())
  if "sensord" in services or "pigeond" in services:
    executables.append(f"{relative_dir}/{CHILD}")
  try:
    # statsd needs build metadata even if its socket is already bound.
    if not (root / "build.json").is_file() and not (root / ".git").exists():
      return None
    if any(p.is_symlink() for p in (root / "rust", root / "rust/bin", directory, manifest)) or not manifest.is_file():
      return None
    if manifest.stat().st_size > 2048:
      return None
    data = manifest.read_bytes()
    if pin is not None and hashlib.sha256(data).hexdigest() != pin:
      return None
    expected = data.decode("ascii").splitlines()
    actual = []
    if libraries:
      lib = directory / "lib"
      if lib.is_symlink() or {p.name for p in lib.iterdir()} != set(libraries):
        return None
      if any((root / parent).is_symlink() for name in assets for parent in Path(name).parents):
        return None
      assets += tuple(f"{relative_dir}/lib/{name}" for name in libraries)
    for relative in (*executables, *assets, *SCHEMAS):
      path = root / relative
      if not path.is_file() or path.is_symlink():
        return None
      with path.open("rb") as stream:
        if relative in executables:
          header = stream.read(20)
          if not os.access(path, os.X_OK) or header[:6] != b"\x7fELF\x02\x01" or header[18:20] != b"\xb7\x00":
            return None
          stream.seek(0)
        digest = hashlib.file_digest(stream, "sha256").hexdigest()
      actual.append(f"{digest}  {relative}")
    if actual != expected:
      return None
    schema = "\n".join(actual[-len(SCHEMAS):]).encode()
    return commands, hashlib.sha256(schema).hexdigest()
  except (OSError, UnicodeError):
    return None


def runtime_binaries(root: Path = Path(BASEDIR)) -> dict[str, str]:
  """Resolve the entire set once at manager startup. Never follow paths from the manifest."""
  mode = os.getenv("SSIKSSIK_RUST", "")
  if mode not in PROFILES or platform.system() != "Linux" or platform.machine() != "aarch64":
    return {}
  variant = c4_variant()
  if variant not in ("20.8", "20.8-ssikssik-bt1", "20.8-ssikssik-bt2"):
    return {}

  relative_dir = "rust/bin" if mode == "1" else f"rust/bin/{mode}"
  services = SERVICES | PROFILES[mode]
  base = _verified_bundle(root, relative_dir, services)
  if base is None:
    return {}
  commands, schema = base
  if mode != "estimators" or variant != "20.8-ssikssik-bt2":
    return commands
  if schema not in UBLOX_SCHEMA_HASHES:
    print(
      f"rust_runtime: unpinned schema {schema[:12]} (expected matching mixed-31 release pins); "
      "stopping at estimators",
      file=sys.stderr,
      flush=True,
    )
    return commands
  decoder = f"{relative_dir}/openpilot-ubloxd"
  decoder_pin, support_pin, guidance_pin = PULL_RELEASES.get(
    schema, (UBLOX_DECODER_SHA256, SUPPORT_MANIFEST_SHA256, GUIDANCE_MANIFEST_SHA256))
  if not _verified_decoder(root / decoder, decoder_pin):
    return commands
  commands["ubloxd"] = decoder

  # Each stage requires its predecessor. The optional services below are independent.
  for folder, group, pin in (("support", SUPPORT, support_pin), ("guidance", GUIDANCE, guidance_pin)):
    stage = _verified_bundle(root, f"rust/bin/{folder}", group, pin)
    if stage is None or stage[1] != schema:
      return commands
    commands.update(stage[0])
  addon_pins = PULL_ADDONS.get(schema, {})
  for folder, (group, pin, assets) in PERIPHERALS.items():
    bundle = _verified_bundle(root, f"rust/bin/{folder}", group, addon_pins.get(folder, pin), assets, OPENCV if assets else ())
    if bundle is not None and bundle[1] == schema:
      commands.update(bundle[0])
  for folder, addon in OFFLINE.items():
    bundle = _verified_bundle(root, f"rust/bin/{folder}", addon.services, addon_pins.get(folder, addon.pin),
                              libraries=addon.libraries)
    if bundle is not None and bundle[1] == schema:
      commands.update(bundle[0])
  return commands


def runtime_command(name: str, binary: str) -> list[str]:
  for addon in OFFLINE.values():
    if name in addon.services:
      # loggerd and bridge retain their original cwd. Scope library lookup to this child.
      path = Path(BASEDIR) / binary
      if addon.libraries:
        return ["/usr/bin/env", f"LD_LIBRARY_PATH={path.parent / 'lib'}", str(path)]
      return [str(path)]
  if name == "xiaoge_data":
    return [binary, "--root", "."]
  if name == "deleter":
    return [binary, "--whole-segments"]
  if name in ("sensord", "pigeond"):
    return [binary, "--launcher", str(Path(binary).with_name(CHILD))]
  return [binary]
