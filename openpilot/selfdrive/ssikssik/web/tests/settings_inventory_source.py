"""Read only source metadata and run the server's pure menu filters on synthetic contexts."""
from __future__ import annotations

import ast
from copy import deepcopy
import json
from pathlib import Path


ROOT = Path(__file__).resolve().parents[3]
SERVICES = ROOT / "ssikssik/server/services"


def inventory():
  data = json.loads((ROOT / "ssikssik_settings.json").read_text(encoding="utf-8"))
  # Isolate the pure functions so neither Params nor the device/network providers
  # are loaded. DEVICE_SETTING_GROUPS contains only names and public defaults.
  device = ast.parse((SERVICES / "device_info.py").read_text(encoding="utf-8"))
  device_groups = next(ast.literal_eval(n.value) for n in device.body
                       if isinstance(n, ast.AnnAssign) and n.target.id == "DEVICE_SETTING_GROUPS")
  source = SERVICES / "settings.py"
  tree = ast.parse(source.read_text(encoding="utf-8"))
  functions = {n.name: n for n in tree.body if isinstance(n, ast.FunctionDef)}
  tree.body = [functions[name] for name in ("group_index", "_label", "build_menu_categories", "filter_settings_catalog_for_brand")]
  scope = {"deepcopy": deepcopy}
  exec(compile(tree, str(source), "exec"), scope)
  groups, by_name, group_list = scope["group_index"](data)
  categories = scope["build_menu_categories"](data, by_name)

  def hidden(brand="", **flags):
    _, _, _, keys = scope["filter_settings_catalog_for_brand"](groups, group_list, categories, brand, **flags)
    return sorted(keys.intersection(by_name))

  # Test axes separately. Hardware-dependent exclusions are named here, never
  # inferred from, or tested against, an actual vehicle fingerprint.
  flags = {
    "unknown": hidden(), "hda1": hidden(hda1_ccnc=True), "mici": hidden(device_type="mici"),
    "hyundai": hidden("hyundai"), "toyota": hidden("toyota"), "ray": hidden("hyundai", ray_pedal_control=True),
    "known": hidden("mock", fingerprint="TEST"), "tesla": hidden("tesla", fingerprint="TEST"),
    "angle": hidden("mock", fingerprint="TEST", angle_control=True),
    "noTorque": hidden("mock", fingerprint="TEST", torque_available=False),
    "usb2canOff": hidden(show_usb2can=False),
  }
  vehicle_keys = {n.value for n in ast.walk(functions["_unavailable_vehicle_settings"])
                  if isinstance(n, ast.Constant) and n.value in by_name}
  return {"catalog": {"items_by_group": groups, "categories": categories}, "devices": device_groups,
          "hidden": flags, "vehicleKeys": sorted(vehicle_keys)}


if __name__ == "__main__":
  print(json.dumps(inventory(), ensure_ascii=False))
