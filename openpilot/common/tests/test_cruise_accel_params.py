import pytest

from openpilot.common.cruise_accel_params import (
  CRUISE_ACCEL_DEFAULTS, CRUISE_ACCEL_KEYS, RETIRED_SEED, migrate_cruise_accel_defaults,
)


class Store(dict):
  def get_int(self, key):
    return int(self[key])

  def put_int(self, key, value):
    self[key] = value

  put_bool = put_int


def accel(store):
  return tuple(store.get(key) for key in CRUISE_ACCEL_KEYS)


def test_untouched_seed_moves_to_current_defaults_once():
  store = Store(zip(CRUISE_ACCEL_KEYS, RETIRED_SEED, strict=True))
  migrate_cruise_accel_defaults(store)
  assert accel(store) == CRUISE_ACCEL_DEFAULTS
  # Choosing the old numbers afterwards is a driver setting.
  store.update(zip(CRUISE_ACCEL_KEYS, RETIRED_SEED, strict=True))
  migrate_cruise_accel_defaults(store)
  assert accel(store) == RETIRED_SEED


@pytest.mark.parametrize("values", [(160, 200, 160, 130, 110, 95, 85), (240, 200, 160, 130, 110, 95, 80), CRUISE_ACCEL_DEFAULTS])
def test_changed_values_are_kept(values):
  store = Store(zip(CRUISE_ACCEL_KEYS, values, strict=True))
  migrate_cruise_accel_defaults(store)
  assert accel(store) == values


def test_missing_values_are_left_for_registry_defaults():
  store = Store({"CruiseMaxVals0": 160})
  migrate_cruise_accel_defaults(store)
  assert accel(store) == (160, *[None] * 6)
  assert store["CruiseAccelDefaultsMigrated"]
