from openpilot.common.ssikssik_param_aliases import PARAM_ALIASES, canonical_param_values, migrate_ssikssik_params


def test_migrate_all_registered_keys_without_overwriting(tmp_path):
  saved = {new: str(index).encode() for index, new in enumerate(PARAM_ALIASES.values())}
  saved["SsikssikCruiseMode"] = b"2"
  (tmp_path / "SsikssikCruiseMode").write_bytes(b"2")
  for old, new in PARAM_ALIASES.items():
    (tmp_path / old).write_bytes(b"1" if old == "CarrotCruiseMode" else saved[new])

  migrate_ssikssik_params(tmp_path)
  # Manager clear_all removes the legacy names only after migration.
  for old in PARAM_ALIASES:
    (tmp_path / old).unlink()
  migrate_ssikssik_params(tmp_path)
  assert {path.name: path.read_bytes() for path in tmp_path.iterdir()} == saved


def test_backup_uses_new_key_and_prefers_explicit_current_value():
  assert canonical_param_values({"CarrotCruiseMode": 3, "CarrotVisionEnabled": 1, "SsikssikVisionEnabled": 0}) == {
    "SsikssikCruiseMode": 3, "SsikssikVisionEnabled": 0,
  }
