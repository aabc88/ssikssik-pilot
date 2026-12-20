def uses_qmi_modem(device_type: str) -> bool:
  """Match the C3 boards that launch_env.sh routes to the ModemManager image."""
  board = device_type.strip(" \t\r\n\x00").lower().removeprefix("comma ")
  return board in ("tici", "c3")
