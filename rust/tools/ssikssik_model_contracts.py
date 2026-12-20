"""Extract the frozen Rust contracts from this fork's internal ONNX files."""
import argparse
import hashlib
import json
import shutil
from pathlib import Path

from openpilot.common.internal_model_catalog import MODELS, ROOT
from openpilot.selfdrive.modeld.get_model_metadata import make_metadata_dict

CONTRACTS = Path(__file__).resolve().parents[1] / "crates/drivingd/models.json"


def model_path(key):
  if key == "k-model":
    return ROOT / "k-model.onnx"
  return ROOT / f"driving_{'supercombo' if key == 'cheddar' else key}.onnx"


def contracts():
  models = {}
  for key in MODELS:
    path = model_path(key)
    data = make_metadata_dict(path)
    shape = data["output_shapes"]["outputs"]
    data["output_shapes"] = {"outputs": shape}
    data["output_slices"] = {name: region.indices(shape[-1])[:2] for name, region in data["output_slices"].items()}
    with path.open("rb") as source:
      models[key] = {"sha256": hashlib.file_digest(source, "sha256").hexdigest(), "metadata": data}
  return models


def build(directory, compiler, library, ids):
  from model_export.offline_compiler import CompilerCommand, OfflineQcomCompiler
  from model_export.offline_pipeline import OfflinePipelineSpec
  from model_export.offline_publish import publish

  expected = json.loads(CONTRACTS.read_text())
  if json.loads(json.dumps(contracts())) != expected:
    raise ValueError("internal ONNX files or metadata differ from the pinned Rust contracts")
  backend = OfflineQcomCompiler(CompilerCommand((str(compiler.resolve()), "--library", str(library.resolve())), 60))
  directory.mkdir(parents=True, exist_ok=True)
  for key in ids:
    if shutil.disk_usage(directory).free < 3 * 1024**3:
      raise OSError("insufficient scratch space for model export")
    dest = directory / ("driving-models" if key == "cd210" else f"driving-models-{key}")
    path = model_path(key)
    spec = OfflinePipelineSpec("driving", path, expected[key]["sha256"], (1344, 760))
    publish(dest, [spec], backend)
    print(key, dest, flush=True)


if __name__ == "__main__":
  parser = argparse.ArgumentParser(description=__doc__)
  parser.add_argument("--output", type=Path)
  parser.add_argument("--compiler", type=Path)
  parser.add_argument("--library", type=Path)
  parser.add_argument("--model", choices=MODELS, action="append")
  args = parser.parse_args()
  if args.output and args.compiler and args.library:
    build(args.output, args.compiler, args.library, args.model or list(MODELS))
  elif any(vars(args).values()):
    parser.error("export needs --output, --compiler and --library")
  else:
    print(json.dumps(contracts(), indent=2, sort_keys=True))
