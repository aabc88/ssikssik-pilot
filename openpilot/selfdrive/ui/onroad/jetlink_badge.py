import pyray as rl

BADGE_WIDTH = 64
BADGE_HEIGHT = 26
# Keep the wordmarks and text independent of the box dimensions.
BADGE_SCALE = 0.95
BADGE_OUTLINE = 2 * BADGE_SCALE
BADGE_INSET = 4 + BADGE_OUTLINE  # Leave 4 px clear beyond the outward outline.
BADGE_GAP = 4 + 2 * BADGE_OUTLINE
BADGE_ROUNDNESS = 0.70  # An 11 px outer radius clears the rounded C4 screen corner.

JETLINK_COLORS = {
  'joining': rl.Color(255, 255, 0, 230),
  'ready': rl.Color(255, 255, 255, 210),
  'running': rl.Color(0, 255, 0, 230),
  'retrying': rl.Color(255, 165, 0, 230),
  'unavailable': rl.Color(255, 0, 0, 230),
}


def draw_badge_box(right, bottom, fill, outline):
  bounds = rl.Rectangle(right - BADGE_WIDTH, bottom - BADGE_HEIGHT, BADGE_WIDTH, BADGE_HEIGHT)
  rl.draw_rectangle_rounded(bounds, BADGE_ROUNDNESS, 8, fill)
  rl.draw_rectangle_rounded_lines_ex(bounds, BADGE_ROUNDNESS, 8, BADGE_OUTLINE, outline)
  return bounds


def draw_jetlink_badge(wordmark: rl.Texture, color: rl.Color, right: float, bottom: float, opacity: float = 1.) -> rl.Rectangle:
  if opacity < 1.:
    color = rl.Color(color.r, color.g, color.b, round(color.a * opacity))
  bounds = draw_badge_box(right, bottom, rl.Color(0, 0, 0, round(150 * opacity)), color)
  # Preserve the original 4x wordmarks for jetSON, vNAVI and NAVI.
  scale = 0.25 * BADGE_SCALE
  x = bounds.x + (bounds.width - wordmark.width * scale) / 2
  y = bounds.y + (bounds.height - wordmark.height * scale) / 2
  rl.draw_texture_ex(wordmark, rl.Vector2(x, y), 0, scale, color)
  return bounds
