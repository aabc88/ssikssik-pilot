"""Compare Rust modeld decoding and actions against actual CPU ONNX outputs, without IPC."""
import argparse
import ast
import json
import subprocess

import numpy as np
import onnxruntime as ort

from openpilot.cereal import log
from openpilot.common.internal_model_catalog import MODELS, ROOT
from openpilot.selfdrive.modeld.constants import ModelConstants, Plan
from openpilot.selfdrive.modeld.parse_model_outputs import DTR6Parser, Parser
from openpilot.selfdrive.navigation.odin import encode_nav_instruction
from ssikssik_model_contracts import CONTRACTS, contracts, model_path


def reference_action():
  # Load just the original pure functions. Importing modeld on a build host
  # would also load the device IPC and CAN extensions.
  env = {"np": np, "log": log, "ModelConstants": ModelConstants, "Plan": Plan, "DT_MDL": 1 / ModelConstants.MODEL_RUN_FREQ}
  sources = [
    (ROOT.parents[1] / "controls/lib/drive_helpers.py", {"smooth_value", "get_accel_from_plan", "get_curvature_from_plan", "curv_from_psis"}),
    (ROOT.parent / "modeld.py", {"get_action_from_model"}),
  ]
  for source, names in sources:
    tree = ast.parse(source.read_text())
    tree.body = [n for n in tree.body if (isinstance(n, ast.FunctionDef) and n.name in names)
                 or (isinstance(n, ast.Assign) and isinstance(n.targets[0], ast.Name)
                     and n.targets[0].id in {"LONG_SMOOTH_SECONDS", "MIN_LAT_CONTROL_SPEED", "MIN_SPEED"})]
    exec(compile(tree, str(source), "exec"), env)
  return env["get_action_from_model"]


def frames(key, count, meta):
  options = ort.SessionOptions()
  options.intra_op_num_threads = 2
  options.log_severity_level = 3
  session = ort.InferenceSession(str(model_path(key)),
                                 options, providers=["CPUExecutionProvider"])
  generator = np.random.default_rng(113)
  recurrent = "new_img" in meta["input_shapes"]
  parser = DTR6Parser() if key == "dtr6" else Parser()
  action = reference_action()
  prev = log.ModelDataV2.Action()
  prev_desire = np.zeros(8, dtype=np.float32)
  hidden = np.zeros(512, dtype=np.float32)
  images = np.zeros((5, 2, 6, 128, 256), dtype=np.uint8)
  desires = np.zeros((100, 8), dtype=np.float32)
  features = np.zeros((96, 512), dtype=np.float32)
  states = {k: np.zeros(s, dtype=np.uint8 if k == "state_img_q" else np.float32)
            for k, s in meta["input_shapes"].items() if k.startswith("state_")}
  for i in range(count):
    speed = [0., 0.3, 1., 2.5, 4., 17., 28.][i % 7]
    delay = 0.12 + 0.01 * (i % 9)
    d = [0, 1, 1, 0, 3, 3, 2, 0, 7][i % 9]
    # K-model masks turns before pulse detection whenever the route map
    # is fresh. Keep the first 12 control inputs comparable to the Rust oracle.
    mapped = key == "k-model" and i % 3 == 2
    if mapped and d in (1, 2, 5, 6):
      d = 0
    right = bool(i % 2)
    inputs = dict(lat_action_t=0.075 + (0.2 if i else 0), long_action_t=0.375,
                  v_ego=speed, lat_smooth_seconds=0.12, v_ego_stopping=0.05)
    desire = (np.arange(8) == d).astype(np.float32)
    desire[0] = 0
    pulse = np.where(desire - prev_desire > .99, desire, 0)
    prev_desire = desire
    traffic = np.array([[not right, right]], dtype=np.float32)
    context = np.array([[speed, delay + 0.1] if key == "dtr6" else [inputs["lat_action_t"], inputs["long_action_t"]]], dtype=np.float32)
    packed = np.concatenate([pulse, traffic[0], context[0], hidden if not recurrent else []]).astype(np.float32)
    images[:-1] = images[1:]
    images[-1] = generator.integers(0, 256, images.shape[1:], dtype=np.uint8)
    if recurrent:
      feed = dict(new_img=images[-1], desire=pulse, traffic_convention=traffic, action_t=context, **states)
      if key == "k-model":
        nav_map = np.zeros((1, 1, 256, 256), dtype=np.float32)
        navigation = np.zeros((1, 47), dtype=np.float32)
        if i % 3:
          navigation = encode_nav_instruction("turn", "right", 100., distance_mode="log1p", include_destination=True)
        if mapped:
          nav_map[:, :, :, 120:134] = 255
        feed.update(nav_map=nav_map, navigation=navigation)
    else:
      desires[:-1], features[:-1] = desires[1:], features[1:]
      desires[-1], features[-1] = pulse, hidden
      feed = dict(img=np.concatenate(images[::4, 0])[None], big_img=np.concatenate(images[::4, 1])[None],
                  desire_pulse=desires.reshape(1, 25, 4, 8).max(axis=2).astype(np.float16),
                  features_buffer=features[::4][None].astype(np.float16), traffic_convention=traffic.astype(np.float16))
      feed["lateral_control_params" if key == "dtr6" else "action_t"] = context.astype(np.float16)
    outputs = dict(zip((out.name for out in session.get_outputs()), session.run(None, feed), strict=True))
    states = {k: outputs["next_" + k] for k in states}
    raw = outputs["outputs"].astype(np.float32)
    if not np.isfinite(raw).all():
      raise ValueError(f"non-finite CPU reference output from {key}")
    heads = {k: raw[:, slice(*s)].copy() for k, s in meta["output_slices"].items()}
    hidden = heads["hidden_state"][0].copy()
    out = parser.parse_outputs(heads)
    prev = action(out, prev, inputs["lat_action_t"], inputs["long_action_t"], speed,
                  inputs["lat_smooth_seconds"], inputs["v_ego_stopping"])
    expected = [out[head + suffix].ravel() for head in ("plan", "pose", "wide_from_device_euler", "road_transform",
                "lane_lines", "road_edges", "lead") for suffix in ("", "_stds")]
    expected += [out[head].ravel() for head in ("lane_lines_prob", "lead_prob", "meta", "desire_state", "desire_pred")]
    request = dict(values=raw[0].tolist(), inputs=inputs, live_delay=delay, desire=d, right=right)
    yield request, expected, packed, prev


def compare(command, key, count, meta):
  samples = list(frames(key, count, meta))
  payload = "".join(json.dumps(row[0], allow_nan=False) + "\n" for row in samples)
  result = subprocess.run([*command, key], text=True, input=payload, stdout=subprocess.PIPE, check=True, timeout=120)
  errors = [0., 0.]
  for line, (_, heads, packed, action) in zip(result.stdout.splitlines(), samples, strict=True):
    row = json.loads(line)
    np.testing.assert_array_equal(np.asarray(row["packed"], dtype=np.float32), packed)
    got = row["action"]
    if got["should_stop"] != action.shouldStop:
      raise AssertionError(f"{key} stop decision differs")
    checks = [(np.concatenate(row["heads"]), np.concatenate(heads)),
              ([got["desired_curvature"], got["desired_acceleration"], got["desired_velocity"]],
               [action.desiredCurvature, action.desiredAcceleration, action.desiredVelocity])]
    for j, (actual, expected) in enumerate(checks):
      np.testing.assert_allclose(actual, expected, rtol=2e-6, atol=1e-6, equal_nan=False)
      errors[j] = max(errors[j], float(np.max(np.abs(np.subtract(actual, expected)))))
  print(json.dumps(dict(model=key, frames=count, max_head_error=errors[0], max_action_error=errors[1])), flush=True)


if __name__ == "__main__":
  parser = argparse.ArgumentParser(description=__doc__)
  parser.add_argument("--frames", type=int, default=32)
  parser.add_argument("command", nargs=argparse.REMAINDER, help="path to ssikssik_prediction, optionally with a VM runner")
  args = parser.parse_args()
  if not args.command or args.frames < 1:
    parser.error("a positive frame count and a replay command are required")
  expected = json.loads(CONTRACTS.read_text())
  if json.loads(json.dumps(contracts())) != expected:
    raise ValueError("ONNX contract drift")
  for key in MODELS:
    compare(args.command, key, args.frames, expected[key]["metadata"])
