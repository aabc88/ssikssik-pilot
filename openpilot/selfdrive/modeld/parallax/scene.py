"""Display-only Parallax geometry. Do not replace the model fields planners consume."""
import numpy as np


# V3 runs on comma without the V2 jetlink.parallax_wire package.
SCENE_FIELDS = (('x', 5), ('lane_y', 20), ('lane_std', 20), ('lane_prob', 4), ('edge_y', 10), ('edge_std', 10),
                ('lead_prob', 3), ('lead', 72))
HORN_T = (0., 2., 4., 6., 8., 10.)
SCENE_SIZE = sum(n for _, n in SCENE_FIELDS)


def pack_scene(scene):
  return np.concatenate([np.asarray(scene[key], dtype=np.float32).reshape(count) for key, count in SCENE_FIELDS])


def publish_horn(model, values):
  if values.shape == (len(HORN_T),) and np.all((values >= 0.) & (values <= 1.)):
    model.modelRequests = dict(t=list(HORN_T), hornProbs=values.tolist())


def publish_scene(model, values):
  if values.shape != (SCENE_SIZE,) or not np.isfinite(values).all() or not (np.diff(values[:5]) > 0).all():
    return
  offset, fields = 0, {}
  for key, count in SCENE_FIELDS:
    fields[key] = values[offset:offset + count]
    offset += count
  for key in ('lane_prob', 'lead_prob'):
    if np.any((fields[key] < 0) | (fields[key] > 1)):
      return
  if (fields['lane_std'] < 0).any() or (fields['edge_std'] < 0).any():
    return
  leads = [dict(prob=float(prob), t=[0., 2., 4., 6., 8., 10.], x=x.tolist(), y=y.tolist(), v=v.tolist(), a=a.tolist())
           for prob, (x, y, v, a) in zip(fields['lead_prob'], fields['lead'].reshape(3, 6, 4).transpose(0, 2, 1), strict=True)]
  model.parallaxScene = dict(x=fields['x'].tolist(), laneLinesY=fields['lane_y'].tolist(),
                             laneLineStds=fields['lane_std'].tolist(), laneLineProbs=fields['lane_prob'].tolist(),
                             roadEdgesY=fields['edge_y'].tolist(), roadEdgeStds=fields['edge_std'].tolist(), leads=leads)
