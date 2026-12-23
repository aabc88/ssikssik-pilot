CRUISE_ACCEL_KEYS = tuple(f"CruiseMaxVals{i}" for i in range(7))
RETIRED_SEED = (160, 200, 160, 130, 110, 95, 80)
CRUISE_ACCEL_DEFAULTS = (160, 160, 120, 100, 80, 70, 60)


def migrate_cruise_accel_defaults(params):
  """Replace the untouched old seed values with the current defaults once.

  The per-speed settings were ignored for a while, so stale seeds would
  silently raise acceleration when the settings became active again. Any
  value the driver changed is kept, as is a later choice of the old numbers.
  """
  marker = "CruiseAccelDefaultsMigrated"
  if params.get(marker) is not None:
    return
  if all(params.get(key) is not None for key in CRUISE_ACCEL_KEYS) and \
     tuple(params.get_int(key) for key in CRUISE_ACCEL_KEYS) == RETIRED_SEED:
    for key, value in zip(CRUISE_ACCEL_KEYS, CRUISE_ACCEL_DEFAULTS, strict=True):
      params.put_int(key, value)
  params.put_bool(marker, True)
