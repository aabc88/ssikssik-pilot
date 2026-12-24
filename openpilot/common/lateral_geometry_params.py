def migrate_lateral_geometry_params(params):
  """Retire the enable switch without activating a previously disabled value."""
  if params.get("CenterToFrontRatioEnabled") is not None:
    if not params.get_bool("CenterToFrontRatioEnabled"):
      params.put_int("CenterToFrontRatio", 0)
    params.remove("CenterToFrontRatioEnabled")


def migrate_steer_actuator_delay(params):
  """Switch the legacy fixed 0.30s default to auto LiveDelay (0) once.

  Preserves any custom value and never overrides a manual 30 set later.
  """
  marker = "SteerActuatorDelayAutoMigrated"
  if params.get(marker) is None:
    if params.get("SteerActuatorDelay") is not None and params.get_int("SteerActuatorDelay") == 30:
      params.put_int("SteerActuatorDelay", 0)
    params.put_bool(marker, True)
