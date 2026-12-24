"""Regression tests for C4 (mici) UI performance optimizations (no compiled .so or GL window)."""
import ast
from collections import namedtuple
from dataclasses import dataclass
from enum import IntEnum, StrEnum
import importlib.util
import json
import os
from pathlib import Path
import re
import sys
import types
from types import SimpleNamespace as NS

import numpy as np
import pytest

from openpilot.common import display_scheduling as ds
from openpilot.common import impact_dashcam
from openpilot.common.filter_simple import FirstOrderFilter
from openpilot.selfdrive.ssikssik import signal_display
from openpilot.selfdrive.ui import b1_badge
from openpilot.selfdrive.ui.offroad_presentation import DoorWake


OPENPILOT_ROOT = Path(__file__).resolve().parents[4]
MICI_ONROAD = OPENPILOT_ROOT / "selfdrive" / "ui" / "mici" / "onroad"
SYSTEM_UI = OPENPILOT_ROOT / "system" / "ui"
SELFDRIVE_UI = OPENPILOT_ROOT / "selfdrive" / "ui"


@dataclass(frozen=True)
class _FakeColor:
  r: int
  g: int
  b: int
  a: int


@dataclass
class _FakeRect:
  x: float = 0.0
  y: float = 0.0
  width: float = 0.0
  height: float = 0.0


@dataclass
class _FakeVec2:
  x: float = 0.0
  y: float = 0.0


def _load_module(monkeypatch, name: str, path: Path):
  spec = importlib.util.spec_from_file_location(name, path)
  assert spec is not None and spec.loader is not None
  module = importlib.util.module_from_spec(spec)
  monkeypatch.setitem(sys.modules, name, module)
  spec.loader.exec_module(module)
  return module


def _load_ast_defs(path: Path, namespace: dict, names: set[str]):
  tree = ast.parse(path.read_text(encoding="utf-8"))
  tree.body = [n for n in tree.body if isinstance(n, (ast.FunctionDef, ast.ClassDef)) and n.name in names]
  exec(compile(tree, str(path), "exec"), namespace)


def _load_ast_methods(path: Path, class_name: str, method_names: set[str], namespace: dict):
  tree = ast.parse(path.read_text(encoding="utf-8"))
  cls = next(n for n in tree.body if isinstance(n, ast.ClassDef) and n.name == class_name)
  methods = [n for n in cls.body if isinstance(n, ast.FunctionDef) and n.name in method_names]
  exec(compile(ast.Module(body=methods, type_ignores=[]), str(path), "exec"), namespace)


# ---------------------------------------------------------------------------
# 1. AugmentedRoadView._calc_frame_matrix
# ---------------------------------------------------------------------------

def test_augmented_road_view_frame_matrix_cache_and_invalidation():
  source = MICI_ONROAD / "augmented_road_view.py"
  tree = ast.parse(source.read_text(encoding="utf-8"))
  cls_node = next(n for n in tree.body if isinstance(n, ast.ClassDef) and n.name == "AugmentedRoadView")
  calc_method = next(n for n in cls_node.body if isinstance(n, ast.FunctionDef) and n.name == "_calc_frame_matrix")

  rl_stub = NS(Rectangle=namedtuple("Rectangle", "x y width height"))
  array_calls = []
  real_np_array = np.array

  class _TrackedNumpy:
    def __getattr__(self, item):
      return getattr(np, item)

    def array(self, *args, **kwargs):
      array_calls.append(len(args))
      return real_np_array(*args, **kwargs)

  class _SM(dict):
    recv_frame = {"liveCalibration": 10}

  car_state = NS(vEgo=15.0)
  ui = NS(sm=_SM(carState=car_state))
  intrinsic = real_np_array([[1000.0, 0.0, 964.0], [0.0, 1000.0, 604.0], [0.0, 0.0, 1.0]])
  default_cam = NS(fcam=NS(intrinsics=intrinsic), ecam=NS(intrinsics=intrinsic))

  namespace = {
    "rl": rl_stub,
    "np": _TrackedNumpy(),
    "ui_state": ui,
    "WIDE_CAM": "wide",
    "CAM_Y_OFFSET": 20,
    "DEFAULT_DEVICE_CAMERA": default_cam,
  }
  subclass = ast.ClassDef(name="SubRoadView", bases=[], keywords=[], body=[calc_method], decorator_list=[])
  exec(compile(ast.fix_missing_locations(ast.Module(body=[subclass], type_ignores=[])), str(source), "exec"), namespace)

  # Instantiate via object.__new__ so __init__ is completely skipped (no _cached_matrix / _cached_matrix_key).
  view = object.__new__(namespace["SubRoadView"])
  transforms = []
  view._content_rect = rl_stub.Rectangle(0.0, 0.0, 536.0, 240.0)
  view.device_camera = default_cam
  view.stream_type = "road"
  view.view_from_calib = real_np_array([[0.0, -1.0, 0.0], [0.0, 0.0, -1.0], [1.0, 0.0, 0.0]])
  view.view_from_wide_calib = real_np_array([[0.0, -1.0, 0.0], [0.0, 0.0, -1.0], [1.0, 0.0, 0.0]])
  view._model_renderer = NS(set_transform=lambda mat: transforms.append(mat.copy()))

  # Initial compute works without __init__ attributes
  m0 = view._calc_frame_matrix(view._content_rect)
  assert m0.shape == (3, 3)
  assert len(transforms) == 1
  arrays_after_first = len(array_calls)
  assert arrays_after_first > 0

  # Cache hit: identical inputs skip recomputation and set_transform
  m1 = view._calc_frame_matrix(view._content_rect)
  assert m1 is m0
  assert len(transforms) == 1
  assert len(array_calls) == arrays_after_first

  # vEgo change inside 10..30 m/s invalidates cache
  car_state.vEgo = 22.0
  m2 = view._calc_frame_matrix(view._content_rect)
  assert m2 is not m0
  assert not np.array_equal(m2, m0)
  assert len(transforms) == 2

  # Clamped speeds (<=10 and >=30) hit cache when zoom stays identical
  car_state.vEgo = 5.0
  m_low_a = view._calc_frame_matrix(view._content_rect)
  assert len(transforms) == 3
  car_state.vEgo = 9.5
  m_low_b = view._calc_frame_matrix(view._content_rect)
  assert m_low_b is m_low_a
  assert len(transforms) == 3

  car_state.vEgo = 31.0
  m_hi_a = view._calc_frame_matrix(view._content_rect)
  assert len(transforms) == 4
  car_state.vEgo = 40.0
  m_hi_b = view._calc_frame_matrix(view._content_rect)
  assert m_hi_b is m_hi_a
  assert len(transforms) == 4

  # calib_time change invalidates cache
  ui.sm.recv_frame["liveCalibration"] = 11
  m_calib = view._calc_frame_matrix(view._content_rect)
  assert m_calib is not m_hi_b
  assert len(transforms) == 5

  # dims change invalidates cache
  view._content_rect = rl_stub.Rectangle(12.0, 4.0, 536.0, 240.0)
  m_dims = view._calc_frame_matrix(view._content_rect)
  assert m_dims is not m_calib
  assert len(transforms) == 6

  # stream_type change invalidates cache; on wide cam vEgo changes do not invalidate
  view.stream_type = "wide"
  m_wide = view._calc_frame_matrix(view._content_rect)
  assert m_wide is not m_dims
  assert len(transforms) == 7
  car_state.vEgo = 18.0
  assert view._calc_frame_matrix(view._content_rect) is m_wide
  assert len(transforms) == 7


# ---------------------------------------------------------------------------
# 2. ModelRenderer.set_transform
# ---------------------------------------------------------------------------

def test_model_renderer_set_transform_only_dirties_on_change(monkeypatch):
  raylib = types.ModuleType("pyray")
  raylib.Color = _FakeColor
  raylib.Rectangle = _FakeRect
  raylib.Vector2 = _FakeVec2
  raylib.Font = object
  raylib.WHITE = _FakeColor(255, 255, 255, 255)

  @dataclass
  class _Gradient:
    start: tuple[float, float]
    end: tuple[float, float]
    colors: list
    stops: list

  class _Widget:
    pass

  stubs = {
    "pyray": raylib,
    "openpilot.cereal": NS(messaging=NS(log_from_bytes=lambda *_: None), car=NS(CarParams=object)),
    "openpilot.common.params": NS(Params=lambda: NS(get=lambda *_: None)),
    "openpilot.selfdrive.locationd.calibrationd": NS(HEIGHT_INIT=(1.22,)),
    "openpilot.selfdrive.ui.ui_state": NS(ui_state=NS(), UIStatus=NS(DISENGAGED=0, ENGAGED=1, OVERRIDE=2)),
    "openpilot.selfdrive.ui.mici.onroad.lead_bar": NS(LeadBar=object, LeadBarTarget=object, LeadInfo=object),
    "openpilot.selfdrive.car.radar_display_alignment": NS(for_fingerprint=lambda *_: None),
    "openpilot.system.ui.lib.application": NS(gui_app=NS(target_fps=60, font=lambda *_: object()), FontWeight=NS(DISPLAY=0)),
    "openpilot.system.ui.lib.text_draw": NS(draw_text_ui_style=lambda *a, **k: None),
    "openpilot.system.ui.lib.shader_polygon": NS(draw_polygon=lambda *a, **k: None, draw_polygon_solid=lambda *a, **k: None, Gradient=_Gradient),
    "openpilot.system.ui.lib.native_geometry": NS(project_ribbon=lambda *a, **k: np.empty((0, 2), dtype=np.float32)),
    "openpilot.system.ui.widgets": NS(Widget=_Widget),
    "openpilot.system.ui.lib.overlay_cache": NS(OverlayLayer=object, DisplayClock=object),
  }
  for mod_name, stub in stubs.items():
    monkeypatch.setitem(sys.modules, mod_name, stub)

  mod = _load_module(monkeypatch, "_test_perf_model_renderer", MICI_ONROAD / "model_renderer.py")
  renderer = object.__new__(mod.ModelRenderer)
  renderer._car_space_transform = np.zeros((3, 3), dtype=np.float32)
  renderer._transform_dirty = False

  # Equal matrix (even float64) does not dirty
  renderer.set_transform(np.zeros((3, 3), dtype=np.float64))
  assert renderer._transform_dirty is False

  # Different matrix marks dirty and stores an independent float32 copy
  mat1 = np.array([[1.0, 2.0, 3.0], [0.0, 1.5, 4.0], [0.0, 0.0, 1.0]], dtype=np.float64)
  renderer.set_transform(mat1)
  assert renderer._transform_dirty is True
  assert renderer._car_space_transform.dtype == np.float32
  np.testing.assert_array_equal(renderer._car_space_transform, mat1.astype(np.float32))
  mat1[0, 0] = 999.0
  assert renderer._car_space_transform[0, 0] == 1.0

  # Equal matrix after clearing dirty leaves _transform_dirty False
  renderer._transform_dirty = False
  renderer.set_transform(np.array([[1.0, 2.0, 3.0], [0.0, 1.5, 4.0], [0.0, 0.0, 1.0]], dtype=np.float32))
  assert renderer._transform_dirty is False

  # Any changed entry marks dirty again
  mat2 = renderer._car_space_transform.copy()
  mat2[1, 2] = 4.5
  renderer.set_transform(mat2)
  assert renderer._transform_dirty is True
  assert renderer._car_space_transform[1, 2] == 4.5


# ---------------------------------------------------------------------------
# 3. TorqueBar._render
# ---------------------------------------------------------------------------

@pytest.fixture
def torque_bar_env(monkeypatch):
  calls = []

  raylib = types.ModuleType("pyray")
  raylib.Color = _FakeColor
  raylib.Rectangle = _FakeRect
  raylib.PURPLE = _FakeColor(128, 0, 128, 255)
  raylib.WHITE = _FakeColor(255, 255, 255, 255)
  raylib.draw_circle = lambda cx, cy, r, color: calls.append(("circle", cx, cy, r, color))

  @dataclass
  class _Gradient:
    start: tuple[float, float]
    end: tuple[float, float]
    colors: list
    stops: list

  class _Widget:
    def __init__(self):
      self._rect = _FakeRect(0.0, 0.0, 536.0, 240.0)

  ui_status = NS(DISENGAGED=0, ENGAGED=1, OVERRIDE=2)
  ui = NS(status=ui_status.DISENGAGED, CP=None)

  def fake_blend(a, b, f):
    f = max(0.0, min(1.0, float(f)))
    return _FakeColor(
      int(a.r + (b.r - a.r) * f),
      int(a.g + (b.g - a.g) * f),
      int(a.b + (b.b - a.b) * f),
      int(a.a + (b.a - a.a) * f),
    )

  stubs = {
    "pyray": raylib,
    "openpilot.selfdrive.ui.mici.onroad": NS(blend_colors=fake_blend),
    "openpilot.selfdrive.ui.ui_state": NS(ui_state=ui, UIStatus=ui_status),
    "openpilot.system.ui.lib.application": NS(gui_app=NS(target_fps=60)),
    "openpilot.system.ui.lib.shader_polygon": NS(
      draw_polygon=lambda rect, pts, color=None, gradient=None: calls.append(("poly", rect, pts, color, gradient)),
      draw_polygon_solid=lambda pts, color: calls.append(("solid", pts, color)),
      Gradient=_Gradient,
    ),
    "openpilot.system.ui.widgets": NS(Widget=_Widget),
  }
  for mod_name, stub in stubs.items():
    monkeypatch.setitem(sys.modules, mod_name, stub)

  mod = _load_module(monkeypatch, "_test_perf_torque_bar", MICI_ONROAD / "torque_bar.py")
  return NS(mod=mod, ui=ui, UIStatus=ui_status, calls=calls, rect=_FakeRect(0.0, 0.0, 536.0, 240.0))


@pytest.mark.parametrize("alpha_x", [0.0, 5e-4, 1e-3])
def test_torque_bar_hidden_early_returns_zero_draws(torque_bar_env, monkeypatch, alpha_x):
  env = torque_bar_env
  bar = env.mod.TorqueBar()
  bar._rect = env.rect
  bar._torque_line_alpha_filter = NS(x=alpha_x, update=lambda _val: alpha_x)
  bar._torque_filter = FirstOrderFilter(0.5, 0.1, 1 / 60)
  monkeypatch.setattr(env.mod, "arc_bar_pts", lambda *a, **k: pytest.fail("arc_bar_pts must not run when hidden"))

  bar._render(env.rect)
  assert env.calls == []


def test_torque_bar_solid_bg_and_slider_span_threshold(torque_bar_env):
  env = torque_bar_env
  env.ui.status = env.UIStatus.ENGAGED
  bar = env.mod.TorqueBar()
  bar._rect = env.rect
  bar._torque_line_alpha_filter = NS(x=1.0, update=lambda _val: 1.0)

  # Near-zero torque (angle span < 1e-3): draws solid background + center dot, skips slider polygon
  bar._torque_filter.x = 1e-5  # span ~ 6.35e-5 < 1e-3
  bar._render(env.rect)
  assert [c[0] for c in env.calls] == ["solid", "circle"]
  assert env.calls[0][1].ndim == 2 and env.calls[0][1].shape[1] == 2

  # Non-trivial torque < 0.5: draws solid background, gradient slider, and center dot
  env.calls.clear()
  bar._torque_filter.x = 0.35
  bar._render(env.rect)
  assert [c[0] for c in env.calls] == ["solid", "poly", "circle"]
  assert isinstance(env.calls[1][4], env.mod.Gradient)

  # High torque >= 0.5: draws solid background and gradient slider, hides center dot
  env.calls.clear()
  bar._torque_filter.x = -0.85
  bar._render(env.rect)
  assert [c[0] for c in env.calls] == ["solid", "poly"]


# ---------------------------------------------------------------------------
# 4. CameraView._render_egl & _update_texture_color_filtering
# ---------------------------------------------------------------------------

@pytest.fixture
def camera_view_env(monkeypatch):
  events = []
  next_handle = [100]

  def fake_create_egl(*args):
    handle = f"egl-{next_handle[0]}"
    next_handle[0] += 1
    events.append(("create_egl", handle, args))
    return handle

  raylib = types.ModuleType("pyray")
  raylib.Rectangle = _FakeRect
  raylib.Vector2 = _FakeVec2
  raylib.Color = _FakeColor
  raylib.Texture = object
  raylib.BLACK = _FakeColor(0, 0, 0, 255)
  raylib.WHITE = _FakeColor(255, 255, 255, 255)
  raylib.ShaderUniformDataType = NS(SHADER_UNIFORM_INT=0)
  raylib.begin_shader_mode = lambda shader: events.append(("begin_shader", shader))
  raylib.end_shader_mode = lambda: events.append(("end_shader",))
  raylib.draw_texture_pro = lambda tex, src, dst, origin, rot, tint: events.append(("draw_texture_pro", tex.id))
  raylib.set_shader_value = lambda shader, loc, val, dtype: events.append(("set_shader_value", loc, val[0], dtype))
  raylib.unload_texture = lambda tex: events.append(("unload_texture", tex))
  raylib.unload_shader = lambda shader: events.append(("unload_shader", shader))

  ui_status = NS(DISENGAGED=0, ENGAGED=1, OVERRIDE=2)
  ui = NS(status=ui_status.DISENGAGED, add_offroad_transition_callback=lambda *_: None)

  class _Widget:
    pass

  stubs = {
    "pyray": raylib,
    "msgq.visionipc": NS(
      VisionIpcClient=object,
      VisionStreamType=NS(VISION_STREAM_ROAD=0, VISION_STREAM_DRIVER=1),
      VisionBuf=object,
    ),
    "openpilot.common.swaglog": NS(cloudlog=NS(debug=lambda *_: None)),
    "openpilot.system.hardware": NS(TICI=True),
    "openpilot.system.ui.lib.application": NS(gui_app=NS()),
    "openpilot.system.ui.lib.egl": NS(
      init_egl=lambda: True,
      create_egl_image=fake_create_egl,
      destroy_egl_image=lambda img: events.append(("destroy_egl", img)),
      bind_egl_image_to_texture=lambda tex_id, img: events.append(("bind_egl", tex_id, img)),
      EGLImage=object,
    ),
    "openpilot.system.ui.widgets": NS(Widget=_Widget),
    "openpilot.selfdrive.ui.ui_state": NS(ui_state=ui, UIStatus=ui_status),
  }
  for mod_name, stub in stubs.items():
    monkeypatch.setitem(sys.modules, mod_name, stub)

  mod = _load_module(monkeypatch, "_test_perf_cameraview", MICI_ONROAD / "cameraview.py")

  cam = object.__new__(mod.CameraView)
  cam.frame = NS(idx=0, width=1928, height=1208, stride=1928, fd=7, uv_offset=1928 * 1208)
  cam.egl_texture = NS(id=42, width=1, height=1)
  cam.egl_images = {}
  cam._bound_egl_idx = None
  cam._texture_needs_update = True
  cam.texture_y = None
  cam.texture_uv = None
  cam.shader = NS(id=9)
  cam._engaged_loc = 11
  cam._engaged_val = [1]
  cam._last_engaged = None
  cam._enhance_driver_loc = 12
  cam._enhance_driver_val = [0]
  cam._last_enhance_driver = None
  cam.available_streams = []
  cam.client = None

  return NS(mod=mod, cam=cam, ui=ui, UIStatus=ui_status, events=events,
            src=_FakeRect(0, 0, 1928, 1208), dst=_FakeRect(0, 0, 536, 240))


def test_camera_view_render_egl_rebinds_only_on_new_frame_or_clear(camera_view_env):
  env = camera_view_env
  cam = env.cam

  # First frame: creates EGL image and binds once
  cam._render_egl(env.src, env.dst)
  binds = [e for e in env.events if e[0] == "bind_egl"]
  assert len(binds) == 1 and binds[0] == ("bind_egl", 42, "egl-100")
  assert cam._texture_needs_update is False
  assert cam._bound_egl_idx == 0

  # Same frame unchanged: skips bind_egl_image_to_texture, still draws
  env.events.clear()
  cam._render_egl(env.src, env.dst)
  assert [e for e in env.events if e[0] == "bind_egl"] == []
  assert [e for e in env.events if e[0] == "create_egl"] == []
  assert ("draw_texture_pro", 42) in env.events

  # New frame on same buffer slot (_texture_needs_update=True): rebinds existing EGL image
  env.events.clear()
  cam._texture_needs_update = True
  cam._render_egl(env.src, env.dst)
  assert [e for e in env.events if e[0] == "create_egl"] == []
  assert [e for e in env.events if e[0] == "bind_egl"] == [("bind_egl", 42, "egl-100")]
  assert cam._texture_needs_update is False

  # Buffer slot changes (idx=1): creates & binds new EGL image even without _texture_needs_update
  env.events.clear()
  cam.frame = NS(idx=1, width=1928, height=1208, stride=1928, fd=8, uv_offset=1928 * 1208)
  cam._render_egl(env.src, env.dst)
  assert [e for e in env.events if e[0] == "bind_egl"] == [("bind_egl", 42, "egl-101")]
  assert cam._bound_egl_idx == 1

  # _clear_textures() clears cached EGL images and _bound_egl_idx -> forces rebind on next render
  env.events.clear()
  cam._clear_textures()
  assert cam.egl_images == {}
  assert cam._bound_egl_idx is None
  assert len([e for e in env.events if e[0] == "destroy_egl"]) == 2

  env.events.clear()
  cam._render_egl(env.src, env.dst)
  assert [e for e in env.events if e[0] == "bind_egl"] == [("bind_egl", 42, "egl-102")]


def test_camera_view_color_filtering_skips_redundant_shader_uniforms(camera_view_env):
  env = camera_view_env
  cam = env.cam

  # First call uploads both engaged and enhance_driver uniforms
  cam._update_texture_color_filtering()
  assert [e for e in env.events if e[0] == "set_shader_value"] == [
    ("set_shader_value", 11, 0, 0),
    ("set_shader_value", 12, 0, 0),
  ]

  # Unchanged status/enhance skips set_shader_value completely
  env.events.clear()
  cam._update_texture_color_filtering()
  assert env.events == []

  # Engaged transition updates only engaged uniform
  env.ui.status = env.UIStatus.ENGAGED
  cam._update_texture_color_filtering()
  assert env.events == [("set_shader_value", 11, 1, 0)]

  # OVERRIDE keeps engaged == 1 -> no redundant upload
  env.events.clear()
  env.ui.status = env.UIStatus.OVERRIDE
  cam._update_texture_color_filtering()
  assert env.events == []

  # enhance_driver change updates only enhance_driver uniform
  cam._enhance_driver_val[0] = 1
  cam._update_texture_color_filtering()
  assert env.events == [("set_shader_value", 12, 1, 0)]

  # Stable again -> no calls
  env.events.clear()
  cam._update_texture_color_filtering()
  assert env.events == []


# ---------------------------------------------------------------------------
# 5. HudRenderer._get_traffic_light_info
# ---------------------------------------------------------------------------

def test_hud_traffic_light_decodes_bytes_str_throttles_and_expires_stale():
  now = [100.0]
  raw_payload = [b'{"lamp": "red", "remain": 12, "ts": 100.0}']
  get_calls = []

  class _StrictParamsMemory:
    # Matches Cython Params.get(key) signature: passing encoding=... raises TypeError.
    def get(self, key: str):
      get_calls.append((now[0], key))
      return raw_payload[0]

  ui = NS(sm=NS(), params_memory=_StrictParamsMemory())
  namespace = {
    "json": json,
    "time": NS(monotonic=lambda: now[0]),
    "ui_state": ui,
    "signal_detection_paused": lambda _sm: False,
  }
  _load_ast_methods(MICI_ONROAD / "hud_renderer.py", "HudRenderer", {"_get_traffic_light_info"}, namespace)
  get_tl = namespace["_get_traffic_light_info"]

  renderer = NS(_debug_traffic_light=False, _traffic_light_next_read=0.0,
                _traffic_light_cached=None, _traffic_light_cached_ts=0.0)

  # Bytes payload decoded without encoding= TypeError
  assert get_tl(renderer) == {"lamp": "red", "remain": 12}
  assert len(get_calls) == 1

  # Throttled within 0.25s window: does not re-read params_memory
  raw_payload[0] = '{"lamp": "green", "remain": 9, "ts": 100.1}'
  now[0] = 100.10
  assert get_tl(renderer) == {"lamp": "red", "remain": 12}
  now[0] = 100.24
  assert get_tl(renderer) == {"lamp": "red", "remain": 12}
  assert len(get_calls) == 1

  # At 0.25s boundary: reads str payload cleanly
  now[0] = 100.25
  assert get_tl(renderer) == {"lamp": "green", "remain": 9}
  assert len(get_calls) == 2

  # Bytearray payload also decodes cleanly on next window
  now[0] = 200.0
  raw_payload[0] = bytearray(b'{"lamp": "left", "remain": 7, "ts": 197.6}')
  assert get_tl(renderer) == {"lamp": "left", "remain": 7}
  assert len(get_calls) == 3

  # Still inside 0.25s throttle window (200.15 < 200.25), but 200.15 - 197.6 = 2.55 > 2.5 -> expires immediately!
  now[0] = 200.15
  assert get_tl(renderer) is None
  assert len(get_calls) == 3


# ---------------------------------------------------------------------------
# 6. impact_dashcam.read_object
# ---------------------------------------------------------------------------

def test_impact_dashcam_read_object_cache_copies_invalidation_and_fallback(tmp_path, monkeypatch):
  monkeypatch.setattr(impact_dashcam, "_READ_CACHE", {})

  class _FileBackedParams:
    def __init__(self, root: Path):
      self.root = root
      self.get_calls = 0

    def get_param_path(self, key: str) -> str:
      return str(self.root / key)

    def get(self, key: str):
      self.get_calls += 1
      p = self.root / key
      return p.read_bytes() if p.exists() else None

  params = _FileBackedParams(tmp_path)
  key = impact_dashcam.NOTICE_KEY

  # Missing file: stat FileNotFoundError skips params.get completely
  assert impact_dashcam.read_object(params, key) == {}
  assert impact_dashcam.read_object(params, key) == {}
  assert params.get_calls == 0

  # Existing file: first read parses via params.get, subsequent unchanged stat skips params.get
  file_path = tmp_path / key
  file_path.write_text('{"token": "t1", "created": 1.0}', encoding="utf-8")
  first = impact_dashcam.read_object(params, key)
  assert first == {"token": "t1", "created": 1.0}
  assert params.get_calls == 1

  # Defensive copy on cache miss return
  first["token"] = "corrupted"
  first["injected"] = True

  second = impact_dashcam.read_object(params, key)
  assert params.get_calls == 1
  assert second == {"token": "t1", "created": 1.0}
  assert second is not first

  # Defensive copy on cache hit return
  second["token"] = "corrupted2"
  assert impact_dashcam.read_object(params, key) == {"token": "t1", "created": 1.0}
  assert params.get_calls == 1

  # Write with changed size/mtime immediately invalidates stat cache
  file_path.write_text('{"token": "t2-updated", "created": 2.5}', encoding="utf-8")
  st_before = os.stat(file_path)
  os.utime(file_path, ns=(st_before.st_atime_ns, st_before.st_mtime_ns + 10_000_000))
  assert impact_dashcam.read_object(params, key) == {"token": "t2-updated", "created": 2.5}
  assert params.get_calls == 2

  # Same-size write with identical mtime + explicit _invalidate_cache reacts immediately
  st_same = os.stat(file_path)
  file_path.write_text('{"token": "t3-updated", "created": 2.5}', encoding="utf-8")
  os.utime(file_path, ns=(st_same.st_atime_ns, st_same.st_mtime_ns))
  impact_dashcam._invalidate_cache(params, key)
  assert impact_dashcam.read_object(params, key) == {"token": "t3-updated", "created": 2.5}
  assert params.get_calls == 3

  # Dict-mock fallback (no get_param_path) reads directly every call
  store = {key: {"token": "mock1"}}
  mock_calls = []

  class _DictMock:
    def get(self, k: str):
      mock_calls.append(k)
      return store.get(k)

  mock_params = _DictMock()
  assert impact_dashcam.read_object(mock_params, key) == {"token": "mock1"}
  store[key] = '{"token": "mock2"}'
  assert impact_dashcam.read_object(mock_params, key) == {"token": "mock2"}
  assert len(mock_calls) == 2


# ---------------------------------------------------------------------------
# 7. shader_polygon.draw_polygon
# ---------------------------------------------------------------------------

def test_shader_polygon_solid_and_uniform_gradient_delegate_to_solid(monkeypatch):
  events = []

  raylib = types.ModuleType("pyray")
  raylib.Color = _FakeColor
  raylib.Rectangle = _FakeRect
  raylib.WHITE = _FakeColor(255, 255, 255, 255)
  raylib.ShaderUniformDataType = NS(
    SHADER_UNIFORM_INT=0, SHADER_UNIFORM_FLOAT=1, SHADER_UNIFORM_VEC2=2, SHADER_UNIFORM_VEC4=3,
  )
  raylib.ffi = NS(new=lambda *a, **k: [0.0] * 80)
  raylib.begin_shader_mode = lambda shader: events.append(("begin_shader", shader))
  raylib.end_shader_mode = lambda: events.append(("end_shader",))
  raylib.draw_triangle_strip = lambda strip, count, color: events.append(("strip", count, color))

  monkeypatch.setitem(sys.modules, "pyray", raylib)
  monkeypatch.setitem(sys.modules, "openpilot.system.ui.lib.application",
                      NS(gui_app=NS(width=536, height=240), GL_VERSION="#version 300 es\n"))
  monkeypatch.setitem(sys.modules, "openpilot.system.ui.lib.native_draw", NS(try_ribbon=lambda *_: False))

  mod = _load_module(monkeypatch, "_test_perf_shader_polygon", SYSTEM_UI / "lib" / "shader_polygon.py")

  rect = _FakeRect(0.0, 0.0, 536.0, 240.0)
  pts = np.array([[0.0, 10.0], [1.0, 5.0], [9.0, 5.0], [10.0, 10.0]], dtype=np.float32)

  solid_calls = []
  real_solid = mod.draw_polygon_solid
  monkeypatch.setattr(mod, "draw_polygon_solid", lambda p, c: (solid_calls.append(c), real_solid(p, c)))

  shader_inits = []
  fake_state = NS(shader="custom-grad", initialize=lambda: shader_inits.append("init"))
  monkeypatch.setattr(mod.ShaderState, "get_instance", classmethod(lambda cls: fake_state))
  monkeypatch.setattr(mod, "_configure_shader_color", lambda *a: events.append(("configure",)))

  # 1) Solid color delegates to draw_polygon_solid with 0 shader switches
  c_blue = _FakeColor(10, 20, 200, 180)
  mod.draw_polygon(rect, pts, color=c_blue)
  assert solid_calls == [c_blue]
  assert shader_inits == []
  assert not any(e[0] in ("begin_shader", "end_shader", "configure") for e in events)

  # 2) Uniform-color Gradient (distinct Color instances with equal RGBA) delegates to draw_polygon_solid
  events.clear()
  solid_calls.clear()
  uniform_grad = mod.Gradient(
    start=(0.0, 1.0), end=(0.0, 0.0),
    colors=[_FakeColor(255, 255, 255, 90), _FakeColor(255, 255, 255, 90), _FakeColor(255, 255, 255, 90)],
    stops=[0.0, 0.5, 1.0],
  )
  mod.draw_polygon(rect, pts, gradient=uniform_grad)
  assert solid_calls == [_FakeColor(255, 255, 255, 90)]
  assert shader_inits == []
  assert not any(e[0] in ("begin_shader", "end_shader", "configure") for e in events)

  # 3) Empty-color Gradient falls back to solid WHITE with 0 shader switches
  events.clear()
  solid_calls.clear()
  mod.draw_polygon(rect, pts, gradient=mod.Gradient(start=(0.0, 1.0), end=(0.0, 0.0), colors=[], stops=[]))
  assert solid_calls == [raylib.WHITE]
  assert shader_inits == []

  # 4) Multi-color Gradient uses custom shader (does NOT call draw_polygon_solid)
  events.clear()
  solid_calls.clear()
  multi_grad = mod.Gradient(
    start=(0.0, 1.0), end=(0.0, 0.0),
    colors=[_FakeColor(255, 0, 0, 200), _FakeColor(0, 255, 0, 0)],
    stops=[0.0, 1.0],
  )
  mod.draw_polygon(rect, pts, gradient=multi_grad)
  assert solid_calls == []
  assert shader_inits == ["init"]
  assert [e[0] for e in events] == ["configure", "begin_shader", "strip", "end_shader"]


# ---------------------------------------------------------------------------
# 8. OverlayState(include_hud=False) vs include_hud=True
# ---------------------------------------------------------------------------

def test_overlay_state_include_hud_false_skips_hud_and_tracks_model_key(monkeypatch):
  signal_calls = []
  signal_val = [(1, False, True)]

  app = NS(mouse_events=[])
  monkeypatch.setitem(sys.modules, "openpilot.system.ui.lib.application", NS(gui_app=app))
  monkeypatch.setitem(
    sys.modules,
    "openpilot.selfdrive.ssikssik.signal_display",
    NS(signal_display_status=lambda: (signal_calls.append(1), signal_val[0])[1]),
  )
  mod = _load_module(monkeypatch, "_test_perf_overlay_state", SELFDRIVE_UI / "overlay_state.py")

  class _SM(dict):
    pass

  # Deliberately omit C3-only HUD fields (carrotMan, radarState payload, vCruiseCluster, usbgpu_*, camera)
  cs = NS(vEgo=15.0, leftBlindspot=False, rightBlindspot=False)
  ss = NS(alertSize=NS(raw=0), alertHudVisual=NS(raw=0), experimentalMode=False)
  lp = NS(allowThrottle=True)
  mv2 = NS(meta=NS(laneChangeState=NS(raw=0)))
  sm = _SM(carState=cs, selfdriveState=ss, longitudinalPlan=lp, modelV2=mv2)
  sm.recv_frame = {"modelV2": 10, "radarState": 10, "liveCalibration": 5, "carParams": 1}
  sm.valid = {"modelV2": True, "radarState": True}
  sm.alive = {"modelV2": True, "radarState": True}
  ui = NS(sm=sm, started=True, started_frame=1, status=1, lat_active=True, show_radar_info=0, is_metric=True)

  state = mod.OverlayState(include_hud=False)
  state.update(ui, None, "road", (False, 0, False))
  assert signal_calls == []
  assert state.enabled is True
  assert state.urgent is False
  assert state.key == state.model_key

  # Continuous 20 Hz model/radar frame ticks and vEgo ripples stay stable so
  # OverlayLayer preserves its alternating 2-frame reuse cadence.
  prev = state.model_key
  sm.recv_frame["modelV2"] = 11
  sm.recv_frame["radarState"] = 11
  cs.vEgo = 25.0
  state.update(ui, None, "road", (False, 0, False))
  assert state.model_key == prev and state.key == prev

  # Discrete state transitions immediately invalidate model_key
  sm.recv_frame["liveCalibration"] = 6
  state.update(ui, None, "road", (False, 0, False))
  assert state.model_key != prev

  prev = state.model_key
  ui.status = 2
  state.update(ui, None, "road", (False, 0, False))
  assert state.model_key != prev

  prev = state.model_key
  state.update(ui, None, "wide", (False, 0, False))
  assert state.model_key != prev
  assert signal_calls == []

  # include_hud=True preserves full HUD key and calls signal_display_status()
  cs.vCruiseCluster = 80.0
  cs.gearShifter = NS(raw=2)
  cs.brakePressed = cs.gasPressed = cs.brakeHoldActive = cs.softHoldActive = cs.carrotCruise = False
  cs.parallaxAutoState = 0
  sm["carControl"] = NS(actuators=NS(parallaxActive=False))
  ss.enabled = True
  lp.xState = lp.trafficState = 0
  sm["carrotMan"] = NS(trafficState=1)
  sm["radarState"] = NS(leadOne=NS(status=True, radarTrackId=7), leadTwo=NS(status=False))
  for svc in ("modelV2", "carState", "radarState", "longitudinalPlan", "carrotMan", "carControl"):
    sm.valid[svc] = True
  sm.alive = dict.fromkeys(("modelV2", "carState", "radarState", "longitudinalPlan", "carrotMan", "carControl"), True)
  ui.usbgpu_active = ui.usbgpu_loading = ui.usbgpu_startup_failed = False
  cam_connected = [True]
  camera = NS(is_connected=lambda: cam_connected[0])

  full_state = mod.OverlayState(include_hud=True)
  full_state.update(ui, camera, "road", (False, 0, False))
  assert len(signal_calls) == 1
  assert full_state.key != full_state.model_key

  old_key, old_model_key = full_state.key, full_state.model_key
  signal_val[0] = (2, False, True)
  full_state.update(ui, camera, "road", (False, 0, False))
  assert len(signal_calls) == 2
  assert full_state.key != old_key
  assert full_state.model_key == old_model_key

  old_key = full_state.key
  sm["carrotMan"].trafficState = 3
  full_state.update(ui, camera, "road", (False, 0, False))
  assert full_state.key != old_key
  assert full_state.model_key == old_model_key


# ---------------------------------------------------------------------------
# 9. SignalStatusReader.read()
# ---------------------------------------------------------------------------

def test_signal_status_reader_stat_cache_ttl_and_deletion(tmp_path, monkeypatch):
  path = tmp_path / "carrot_signal_display.json"

  def write_packet(ts: float, frame_id: int, raw_state: str):
    payload = {
      "version": 1,
      "stream": "road",
      "size": list(signal_display.SIZE),
      "frame_id": frame_id,
      "timestamp": ts,
      "session": "sess-1",
      "tracks": [{"id": 1, "box": [10, 10, 50, 50], "state": raw_state, "raw": raw_state, "age": 0}],
    }
    tmp = path.with_suffix(".tmp")
    tmp.write_text(json.dumps(payload), encoding="utf-8")
    tmp.replace(path)

  loads_calls = []
  real_loads = json.loads
  monkeypatch.setattr(signal_display, "display_requested", lambda *_a, **_k: True)
  monkeypatch.setattr(signal_display.json, "loads", lambda data, *a, **k: (loads_calls.append(1), real_loads(data, *a, **k))[1])

  reader = signal_display.SignalStatusReader(path=path)
  write_packet(100.0, 10, "red")

  # Initial read parses JSON once
  assert reader.read(now=100.0) == (1, False, True)
  assert len(loads_calls) == 1

  # Unchanged os.stat past 0.05s read interval reuses cached record without re-parsing JSON
  assert reader.read(now=100.10) == (1, False, True)
  assert len(loads_calls) == 1

  # Past MAX_AGE (0.35s) within DISPLAY_HOLD (2.0s): held=True, still 0 extra JSON parses
  assert reader.read(now=100.50) == (1, True, True)
  assert len(loads_calls) == 1

  # Past DISPLAY_HOLD (2.0s): TTL expires without re-parsing unchanged file
  assert reader.read(now=102.10) == (0, False, False)
  assert len(loads_calls) == 1
  assert reader.read(now=102.20) == (0, False, False)
  assert len(loads_calls) == 1

  # Fresh packet via atomic replace (new inode/mtime) re-parses JSON once
  write_packet(105.0, 11, "green")
  assert reader.read(now=105.0) == (2, False, True)
  assert len(loads_calls) == 2

  # Deleting file clears cached state and file signature on next read
  path.unlink()
  assert reader.read(now=105.10) == (0, False, False)
  assert reader._record is None
  assert reader._stat_sig is None


# ---------------------------------------------------------------------------
# 10. DoorWake.poll(offroad=False)
# ---------------------------------------------------------------------------

def test_door_wake_zero_onroad_reads_rebaseline_and_rising_edge(tmp_path):
  door_file = tmp_path / "OffroadDoorOpen"
  door_file.write_bytes(b"0")
  wake = DoorWake(door_file)

  reads = []
  real_read = wake._read
  wake._read = lambda: (reads.append(1), real_read())[1]

  # While onroad (offroad=False): 0 file reads even if file changes
  assert wake.poll(offroad=False) is False
  door_file.write_bytes(b"1")
  assert wake.poll(offroad=False) is False
  assert wake.poll(offroad=False) is False
  assert len(reads) == 0

  # First offroad=True call refreshes baseline to current open state (True) without false wake
  assert wake.poll(offroad=True) is False
  assert len(reads) == 1
  assert wake.last_open is True

  # Steady open stays False
  assert wake.poll(offroad=True) is False
  assert len(reads) == 2

  # Closing door sets last_open=False (no wake)
  door_file.write_bytes(b"0")
  assert wake.poll(offroad=True) is False
  assert wake.last_open is False

  # Rising edge (0 -> 1) triggers wake once
  door_file.write_bytes(b"1")
  assert wake.poll(offroad=True) is True
  assert wake.poll(offroad=True) is False

  # Returning onroad and coming back offroad with door closed refreshes baseline to False, then triggers on open
  reads.clear()
  door_file.write_bytes(b"0")
  assert wake.poll(offroad=False) is False
  assert len(reads) == 0
  assert wake.poll(offroad=True) is False
  assert len(reads) == 1 and wake.last_open is False
  door_file.write_bytes(b"1")
  assert wake.poll(offroad=True) is True


# ---------------------------------------------------------------------------
# 11. DisplayScheduler.update()
# ---------------------------------------------------------------------------

def test_display_scheduler_steady_backoff_preserves_nice_and_reverts(monkeypatch):
  workers = {11: {"aff": {0}, "nice": 0, "policy": 1}, 12: {"aff": {0}, "nice": 0, "policy": 0}}
  now = [10.0]
  sweep_times = []

  def fake_thread_ids(pid="self"):
    sweep_times.append((now[0], pid))
    return list(workers)

  monkeypatch.setattr(ds, "thread_ids", fake_thread_ids)
  monkeypatch.setattr(ds, "core_online", lambda _core: True)
  monkeypatch.setattr(ds.time, "monotonic", lambda: now[0])
  monkeypatch.setattr(os, "SCHED_OTHER", 0, raising=False)
  monkeypatch.setattr(os, "PRIO_PROCESS", 0, raising=False)
  monkeypatch.setattr(os, "sched_param", lambda prio: prio, raising=False)
  monkeypatch.setattr(os, "sched_getscheduler", lambda tid: workers[tid]["policy"], raising=False)
  monkeypatch.setattr(os, "sched_setscheduler", lambda tid, pol, _p: workers[tid].__setitem__("policy", pol), raising=False)
  monkeypatch.setattr(os, "sched_getaffinity", lambda tid: workers[tid]["aff"], raising=False)
  monkeypatch.setattr(os, "sched_setaffinity", lambda tid, cores: workers[tid].__setitem__("aff", set(cores)), raising=False)
  monkeypatch.setattr(os, "getpriority", lambda _k, tid: workers[tid]["nice"], raising=False)
  monkeypatch.setattr(os, "setpriority", lambda _k, tid, nice: workers[tid].__setitem__("nice", nice), raising=False)

  sched = ds.DisplayScheduler(6, enabled=False)
  sched.enabled = True

  # Initial onroad sweep: enforces SCHED_OTHER / nice 19 / core 6 and schedules active 0.5s check
  sched.update(True)
  assert all(w == {"aff": {6}, "nice": ds.DISPLAY_NICE, "policy": os.SCHED_OTHER} for w in workers.values())
  assert sched.next_check == pytest.approx(10.0 + ds.ACTIVE_CHECK_INTERVAL_S)
  assert len(sweep_times) == 1

  # Second sweep at +0.5s finds steady state -> backs off to 2.0s while preserving SCHED_OTHER / nice 19
  now[0] = 10.5
  sched.update(True)
  assert sched.next_check == pytest.approx(10.5 + ds.STEADY_CHECK_INTERVAL_S)
  assert all(w == {"aff": {6}, "nice": ds.DISPLAY_NICE, "policy": os.SCHED_OTHER} for w in workers.values())
  assert len(sweep_times) == 2

  # Intermediate calls inside the 2.0s window do not re-sweep
  now[0] = 11.5
  sched.update(True)
  now[0] = 12.49
  sched.update(True)
  assert len(sweep_times) == 2

  # New thread detected at +2.0s -> placed at SCHED_OTHER / nice 19 and interval reverts to 0.5s
  workers[13] = {"aff": {0}, "nice": 0, "policy": 1}
  now[0] = 12.5
  sched.update(True)
  assert len(sweep_times) == 3
  assert workers[13] == {"aff": {6}, "nice": ds.DISPLAY_NICE, "policy": os.SCHED_OTHER}
  assert sched.next_check == pytest.approx(12.5 + ds.ACTIVE_CHECK_INTERVAL_S)

  # Even a pre-adjusted new thread (inherited policy/nice/aff) reverts backoff to 0.5s
  now[0] = 13.0
  sched.update(True)
  assert sched.next_check == pytest.approx(13.0 + ds.STEADY_CHECK_INTERVAL_S)
  workers[14] = {"aff": {6}, "nice": ds.DISPLAY_NICE, "policy": os.SCHED_OTHER}
  now[0] = 15.0
  sched.update(True)
  assert sched.next_check == pytest.approx(15.0 + ds.ACTIVE_CHECK_INTERVAL_S)

  # Reach steady state again, then onroad transition bypasses 2.0s backoff immediately and reverts to 0.5s
  now[0] = 15.5
  sched.update(True)
  assert sched.next_check == pytest.approx(15.5 + ds.STEADY_CHECK_INTERVAL_S)

  now[0] = 16.0  # well before 17.5
  sched.update(False)
  assert sched.next_check == pytest.approx(16.0 + ds.ACTIVE_CHECK_INTERVAL_S)
  assert all(w == {"aff": ds.LITTLE_CORES, "nice": 0, "policy": os.SCHED_OTHER} for w in workers.values())

  now[0] = 16.1
  sched.update(True)
  assert sched.next_check == pytest.approx(16.1 + ds.ACTIVE_CHECK_INTERVAL_S)
  assert all(w == {"aff": {6}, "nice": ds.DISPLAY_NICE, "policy": os.SCHED_OTHER} for w in workers.values())


# ---------------------------------------------------------------------------
# 12. font_fallback & gui_label elision cache
# ---------------------------------------------------------------------------

def _make_fake_font(texture_id: int, chars: str, empty: str = ""):
  all_chars = sorted(set(chars) | set(empty))
  return NS(
    texture=NS(id=texture_id),
    glyphCount=len(all_chars),
    glyphs=[NS(value=ord(c), advanceX=0 if c in empty else 10) for c in all_chars],
    recs=[NS(width=0 if c in empty else 10, height=0 if c in empty else 10) for c in all_chars],
  )


def test_font_fallback_ascii_fast_path_cache_and_invalidation(monkeypatch):
  app_path = SYSTEM_UI / "lib" / "application.py"
  scope = {
    "BIG_UI": False,
    "StrEnum": StrEnum,
    "rl": NS(Font=object),
    "_KOREAN_TEXT_RE": re.compile(r"[\u1100-\u11ff\u3130-\u318f\uac00-\ud7a3]"),
  }
  _load_ast_defs(app_path, scope, {"FontWeight", "font_fallback"})
  _load_ast_methods(app_path, "GuiApplication", {"font_supports_text"}, scope)

  weights = scope["FontWeight"]
  ascii_printable = "".join(map(chr, range(32, 127)))
  normal = _make_fake_font(1, ascii_printable, empty="한글경로⚙")
  korean_v1 = _make_fake_font(2, ascii_printable + "한글경로", empty="⚙")
  korean_v2 = _make_fake_font(4, ascii_printable + "한글경로", empty="⚙")
  unifont_v1 = _make_fake_font(3, ascii_printable + "한글경로⚙")
  unifont_v2 = _make_fake_font(5, ascii_printable + "한글경로⚙")

  loaded = {weights.NORMAL: normal, weights.KOREAN: korean_v1, weights.UNIFONT: unifont_v1}
  supports_calls = []
  has_font_calls = []

  app = NS(
    _font_coverage={},
    _font_ascii_printable={},
    _font_fallback_cache={},
    has_font=lambda w: (has_font_calls.append(w), w in loaded)[1],
    font=loaded.__getitem__,
  )
  real_supports = scope["font_supports_text"]
  app.font_supports_text = lambda f, t: (supports_calls.append((f.texture.id, t)), real_supports(app, f, t))[1]
  scope["gui_app"] = app
  monkeypatch.setitem(sys.modules, "openpilot.system.ui.lib.emoji", NS(find_emoji=lambda _t: []))

  # Warm coverage + _font_ascii_printable (as _load_fonts does)
  assert app.font_supports_text(normal, "") is True
  assert app._font_ascii_printable[1] is True
  supports_calls.clear()
  has_font_calls.clear()

  # Printable ASCII fast-path returns normal with 0 font_supports_text and 0 has_font calls
  assert scope["font_fallback"](normal, "100 km/h MAX") is normal
  assert supports_calls == []
  assert has_font_calls == []

  # Non-ASCII Korean lookup resolves to korean_v1 and caches the decision
  assert scope["font_fallback"](normal, "한글 경로") is korean_v1
  assert len(supports_calls) > 0
  supports_calls.clear()

  # Cache hit skips font_supports_text completely
  assert scope["font_fallback"](normal, "한글 경로") is korean_v1
  assert supports_calls == []

  # Replacing KOREAN font invalidates cache key and selects korean_v2
  loaded[weights.KOREAN] = korean_v2
  assert scope["font_fallback"](normal, "한글 경로") is korean_v2
  assert len(supports_calls) > 0
  supports_calls.clear()
  assert scope["font_fallback"](normal, "한글 경로") is korean_v2
  assert supports_calls == []

  # Replacing UNIFONT invalidates cache key and selects unifont_v2
  assert scope["font_fallback"](normal, "한글 ⚙") is unifont_v1
  supports_calls.clear()
  assert scope["font_fallback"](normal, "한글 ⚙") is unifont_v1
  assert supports_calls == []

  loaded[weights.UNIFONT] = unifont_v2
  assert scope["font_fallback"](normal, "한글 ⚙") is unifont_v2
  assert len(supports_calls) > 0


def test_gui_label_elision_cache_avoids_repeated_measurements():
  draw_calls = []
  measure_calls = []

  def fake_measure(font, text, font_size, spacing=0):
    measure_calls.append((font.texture.id, text, font_size))
    return _FakeVec2(len(text) * 10.0, float(font_size))

  rl_stub = NS(
    Rectangle=_FakeRect,
    Vector2=_FakeVec2,
    Color=_FakeColor,
    draw_text_ex=lambda font, text, pos, size, spacing, color: draw_calls.append((font.texture.id, text, pos.x, pos.y)),
  )
  active_font = [NS(texture=NS(id=1))]
  namespace = {
    "IntEnum": IntEnum,
    "rl": rl_stub,
    "FontWeight": NS(NORMAL=0),
    "DEFAULT_TEXT_SIZE": 20,
    "DEFAULT_TEXT_COLOR": _FakeColor(255, 255, 255, 255),
    "gui_app": NS(font=lambda _w: active_font[0]),
    "font_fallback": lambda font, _text=None: font,
    "measure_text_cached": fake_measure,
  }
  _load_ast_defs(SYSTEM_UI / "lib" / "application.py", namespace, {"TextAlignment", "TextAlignmentVertical"})
  _load_ast_defs(SYSTEM_UI / "widgets" / "label.py", namespace, {"gui_label"})

  gui_label = namespace["gui_label"]
  long_text = "Seoul Gangnam Teheran-ro 152 Long Street Name"
  rect = _FakeRect(10.0, 20.0, 100.0, 40.0)

  # First call performs full measurement + binary-search elision measurements
  gui_label(rect, long_text, font_size=20)
  first_measures = len(measure_calls)
  assert first_measures >= 4
  assert draw_calls[-1][1].endswith("...")
  assert len(draw_calls[-1][1]) * 10 <= rect.width
  expected_draw = draw_calls[-1]

  # Second call with identical (font, text, size, width) hits elide cache -> only 1 initial measure call
  measure_calls.clear()
  gui_label(rect, long_text, font_size=20)
  assert len(measure_calls) == 1
  assert draw_calls[-1] == expected_draw

  # Different width misses elide cache and recomputes elided string
  measure_calls.clear()
  wider = _FakeRect(10.0, 20.0, 160.0, 40.0)
  gui_label(wider, long_text, font_size=20)
  assert len(measure_calls) >= 4
  assert len(draw_calls[-1][1]) > len(expected_draw[1])


# ---------------------------------------------------------------------------
# 13. b1_badge.current_status()
# ---------------------------------------------------------------------------

def test_b1_badge_backs_off_missing_enrolled_to_3s(tmp_path, monkeypatch):
  enrolled = tmp_path / "b1-monitor.json"
  status_path = tmp_path / "carrot-b1-link.json"
  now = [10.0]

  monkeypatch.setattr(b1_badge, "ENROLLED", enrolled)
  monkeypatch.setattr(b1_badge, "STATUS", status_path)
  monkeypatch.setattr(b1_badge, "_next", 0.0)
  monkeypatch.setattr(b1_badge, "_state", None)
  monkeypatch.setattr(b1_badge, "_status_sig", None)
  monkeypatch.setattr(b1_badge, "_status_record", None)
  monkeypatch.setattr(b1_badge.time, "monotonic", lambda: now[0])

  read_calls = []
  real_read_cached = b1_badge._read_status_cached
  monkeypatch.setattr(
    b1_badge,
    "_read_status_cached",
    lambda t, enr, p: (read_calls.append(t), real_read_cached(t, enr, p))[1],
  )

  # Missing ENROLLED returns None and backs off for 3.0s
  assert b1_badge.current_status() is None
  assert read_calls == [10.0]
  assert b1_badge._next == pytest.approx(13.0)

  # Repeated calls before 13.0 do not re-check filesystem
  for t in (10.5, 11.5, 12.99):
    now[0] = t
    assert b1_badge.current_status() is None
  assert read_calls == [10.0]

  # At 13.0 (after 3.0s backoff), checks again and schedules another 3.0s backoff while still missing
  now[0] = 13.0
  assert b1_badge.current_status() is None
  assert read_calls == [10.0, 13.0]
  assert b1_badge._next == pytest.approx(16.0)

  # Once enrolled & live status exist, switches to active 0.35s poll interval
  enrolled.write_text("{}", encoding="utf-8")
  status_path.write_text(json.dumps({"time": 16.0, "state": "ready"}), encoding="utf-8")
  now[0] = 16.0
  assert b1_badge.current_status() == "ready"
  assert read_calls == [10.0, 13.0, 16.0]
  assert b1_badge._next == pytest.approx(16.35)

  # Unchanged status file at +0.4s re-polls at active interval without re-parsing JSON
  loads_calls = []
  real_loads = json.loads
  monkeypatch.setattr(b1_badge.json, "loads", lambda data, *a, **k: (loads_calls.append(1), real_loads(data, *a, **k))[1])
  now[0] = 16.4
  assert b1_badge.current_status() == "ready"
  assert read_calls == [10.0, 13.0, 16.0, 16.4]
  assert loads_calls == []
