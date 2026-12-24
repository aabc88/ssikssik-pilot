"""Run the staged daemons with synthetic video on an isolated Linux ARM64 host."""
import argparse
import ast
import asyncio
import contextlib
import json
import os
from pathlib import Path
import signal
import subprocess
import tempfile
import time
from unittest.mock import patch  # noqa: TID251 - scope the peer to loopback without additional dependencies

from openpilot.system.manager.rust_offline import OFFLINE
from openpilot.system.manager.rust_runtime import runtime_command


@contextlib.contextmanager
def service(root, env, name, *args):
  folder, binary = next((folder, group.services[name]) for folder, group in OFFLINE.items() if name in group.services)
  command = runtime_command(name, f"rust/bin/{folder}/{binary}")
  with subprocess.Popen([*command, *args], cwd=root, env=dict(env, MANAGER_DAEMON=name)) as proc:
    try:
      time.sleep(0.5)
      assert proc.poll() is None, (name, proc.returncode)
      yield
    finally:
      if proc.poll() is None:
        proc.send_signal(signal.SIGINT)
        try:
          proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
          proc.kill()
          raise
    assert proc.returncode in ((0, -signal.SIGINT) if name == "ssikssik_bluetooth" else (0,)), (name, proc.returncode)


def check_receiver(root, env, params):
  import requests
  from websockets.sync.client import connect

  # Get the actual phone catalog without importing the device's Python IPC extensions.
  catalog = {}
  source = Path("openpilot/selfdrive/ssikssik/ssikssik_navi.py")
  for node in ast.parse(source.read_text()).body:
    if isinstance(node, ast.Assign) and getattr(node.targets[0], 'id', '') in ('JSON_NAMES', 'IMAGE_NAMES', 'RENDER_NAMES'):
      catalog[node.targets[0].id] = ast.literal_eval(node.value)
  streams = [{"kind": k, "name": n, "schema_version": 1} for k in ('json', 'image', 'render') for n in catalog[k.upper() + '_NAMES']]
  (params / "ClusterNaviMapFps").write_text("invalid")
  with service(root, env, "ssikssik_navi", "--host", "127.0.0.1", "--port", "31921", "--no-beacon"):
    url = "ws://127.0.0.1:31921/api/navi/ws/v2"
    for speed in (42, 43):
      with connect(url + "/control/10.0.0") as control:
        control.send(json.dumps({"type": "requirements_query", "protocol_version": 2, "app_version": "test", "catalog_revision": 1, "streams": streams}))
        reply = json.loads(control.recv(timeout=3))
        assert len(reply["streams"]) == len(streams) == 28
        sid = reply["session_id"]
        handle = next(v for v in reply["streams"] if v["name"] == "vehicle")["stream_handle"]
        with connect(f"{url}/json/{sid}/vehicle") as item:
          item.send(json.dumps({"type": "item_update", "protocol_version": 2, "session_id": sid, "manifest_revision": reply["revision"],
                                   "schema_version": 1, "kind": "json", "name": "vehicle", "stream_handle": handle, "sequence": 1,
                                   "source_timestamp_ms": 1234, "sent_at_ms": 1235, "present": True, "value": {"speed_kph": speed}}))
          for _ in range(50):
            health = requests.get("http://127.0.0.1:31921/health", timeout=2).json()
            if health["session_received_count"]:
              break
            time.sleep(0.02)
          assert health["items"]["json:vehicle"]["value"]["speed_kph"] == speed


def check_buttons(root, env):
  for name in ("sys", "devices", "bt"):
    (root / name).mkdir()
  with service(root, env, "ssikssik_bluetooth", "--runtime-root", root / "bt", "--sysfs", root / "sys",
               "--devices", root / "devices", "--config", root / "bluetooth.json"):
    for name in ("cruise", "lane", "attention", "blinker"):
      assert not json.loads((root / "bt" / f"{name}.json").read_text())["events"]
  assert json.loads((root / "bt/status.json").read_text())["stopped"]


async def check_peer(root, env, params, vision):
  from aiortc import RTCPeerConnection, RTCConfiguration, RTCSessionDescription
  import requests

  name = "ssikssik_webrtcd" if vision else "webrtcd"
  url = "http://127.0.0.1:31922/stream"
  with service(root, env, name, "--loopback", "--port", "31922"):
    for _ in range(2):
      pc = RTCPeerConnection(RTCConfiguration(iceServers=[]))
      try:
        video = pc.addTransceiver("video", direction="recvonly")
        video.setCodecPreferences([x for x in video.receiver.getCapabilities("video").codecs if x.mimeType == "video/H264"])
        with patch("aioice.ice.get_host_addresses", return_value=["127.0.0.1"]):
          await pc.setLocalDescription(await pc.createOffer())
        body = {"sdp": pc.localDescription.sdp, "cameras": ["road"], "client_id": "test"}
        response = await asyncio.to_thread(requests.post, url, json=body, timeout=5)
        response.raise_for_status()
        await pc.setRemoteDescription(RTCSessionDescription(**response.json()))
        frame = await asyncio.wait_for(video.receiver.track.recv(), timeout=5)
        assert frame.width == frame.height == 64
        if vision:
          other = await asyncio.to_thread(requests.post, url, json={**body, "client_id": "other"}, timeout=3)
          assert other.status_code == 409 and other.json()["code"] == "carrot_vision_busy"
          assert (params / "SsikssikVisionActive").read_bytes() == b"1"
      finally:
        await pc.close()
  if vision:
    assert (params / "SsikssikVisionActive").read_bytes() == b"0"


def check_logs(root, env, frame):
  import av
  import zmq
  import zstandard

  with service(root, env, "loggerd"):
    with service(root, env, "bridge"), zmq.Context() as context, context.socket(zmq.SUB) as sub:
      h = 0xcbf29ce484222325
      for byte in b"livestreamRoadEncodeData":
        h = ((h ^ byte) * 0x100000001b3) & ((1 << 64) - 1)
      sub.setsockopt(zmq.SUBSCRIBE, b"")
      sub.setsockopt(zmq.RCVTIMEO, 3000)
      sub.connect(f"tcp://127.0.0.1:{8023 + h % (65535 - 8023)}")
      assert frame.read_bytes() in sub.recv()
    time.sleep(4.6)
  segments = sorted((root / "logs").glob("*--*"))
  assert len(segments) >= 2
  for segment in segments[:2]:
    for name in ("qlog.zst", "rlog.zst"):
      with (segment / name).open("rb") as stream, zstandard.ZstdDecompressor().stream_reader(stream) as reader:
        assert len(reader.read()) > 100
    with av.open(str(segment / "qcamera.ts")) as clip:
      assert next(clip.decode(video=0)).width == 64


def main():
  if Path("/TICI").exists() or not __debug__:
    raise RuntimeError("requires an isolated host with assertions enabled")
  parser = argparse.ArgumentParser(description=__doc__)
  parser.add_argument("release", type=Path)
  release = parser.parse_args().release.resolve()
  os.chdir(Path(__file__).resolve().parents[2])
  with tempfile.TemporaryDirectory() as tmp, tempfile.TemporaryDirectory(prefix="msgq_rust-probe-media-", dir="/dev/shm") as ipc:
    root = Path(tmp)
    prefix = Path(ipc).name.removeprefix("msgq_")
    params = root / "params" / prefix
    params.mkdir(parents=True)
    (root / "logs").mkdir()
    (root / "build.json").write_text(json.dumps({"openpilot": {"git_origin": "local", "version": "test"}}))
    env = dict(os.environ, HOME=tmp, OPENPILOT_PREFIX=prefix, PARAMS_ROOT=str(root / "params"),
               OPENPILOT_BASEDIR=tmp, LOG_ROOT=str(root / "logs"))
    check_receiver(root, env, params)
    check_buttons(root, env)
    frame = root / "frame.h264"
    ffmpeg = Path(os.environ["OPENPILOT_BUILD_STORE"]) / "sdk/ffmpeg"
    subprocess.run([ffmpeg / "bin/ffmpeg", "-loglevel", "error", "-f", "lavfi", "-i", "color=c=blue:s=64x64:r=20",
                    "-frames:v", "1", "-c:v", "libx264", "-threads", "1", frame], check=True,
                   env=dict(env, LD_LIBRARY_PATH=str(ffmpeg / "lib")))
    with subprocess.Popen([release / "examples/ssikssik_media", frame], cwd=root, env=env) as publisher:
      try:
        asyncio.run(check_peer(root, env, params, True))
        asyncio.run(check_peer(root, env, params, False))
        check_logs(root, env, frame)
      finally:
        publisher.terminate()
  print("ARM64 receiver, buttons, WebRTC, bridge and log rotation passed")


if __name__ == "__main__":
  main()
