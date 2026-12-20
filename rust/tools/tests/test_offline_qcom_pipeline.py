from __future__ import annotations

from pathlib import Path

import pytest

from model_export import ExportError
from model_export.offline_pipeline import OfflinePipelineSpec, build_pipeline


@pytest.mark.parametrize("camera", [(1344, 760), (1928, 1208)])
def test_exact_driver_pipeline_preserves_source_warp_when_camera_is_supported(camera: tuple[int, int]) -> None:
    # Given the exact source driver model and original TICI camera dimensions.
    source = Path(__file__).resolve().parents[3] / "openpilot/selfdrive/modeld/models/dmonitoring_model.onnx"
    spec = OfflinePipelineSpec("driver", source,
                               "107163fb8f7846310db4e4b1a2354dd9cd19ef707647463225c8049c3b5c2af0", camera)

    # When the original warp and model graph are captured without numeric input execution.
    pipeline = build_pipeline(spec)

    # Then source external bindings and independent stage boundaries survive.
    assert tuple(stage.name for stage in pipeline.stages) == ("prepare", "model")
    assert set(pipeline.model.bindings.inputs) == {"frame", "transform", "calib"}
    assert set(pipeline.model.bindings.outputs) == {"model", "warped"}
    assert pipeline.model.bindings.outputs["warped"].shape == (1, 1440 * 960)
    assert pipeline.model.bindings.outputs["model"].shape == (1, 553)
    assert all(stage.linear.src for stage in pipeline.stages)


def test_offline_pipeline_rejects_camera_when_source_has_no_contract() -> None:
    # Given a camera outside both original build configurations.
    spec = OfflinePipelineSpec("driver", Path("unread.onnx"), "0" * 64, (100, 100))

    # When an offline pipeline is requested.
    with pytest.raises(ExportError, match="camera"):
        build_pipeline(spec)


def test_k_model_packs_navigation_and_retains_all_five_histories() -> None:
    source = Path(__file__).resolve().parents[3] / "openpilot/selfdrive/modeld/models/k-model.onnx"
    pipeline = build_pipeline(OfflinePipelineSpec(
        "driving", source, "12d1f814523f55349ea00e45485865c24096b4fc2398c0d088c89e6f06722423", (1344, 760)))
    bindings = pipeline.model.bindings
    assert [stage.name for stage in pipeline.stages] == ["prepare", "policy"]
    assert bindings.inputs["packed_npy_inputs"].shape == (12 + 256 * 256 + 47,)
    assert bindings.outputs["warped"].shape == (2, 6, 128, 256)
    assert bindings.outputs["model"].shape == (1, 18580)
    queues = {name for name in bindings.inputs if name.startswith("state_")}
    assert queues == {"state_img_q", "state_desire_q", "state_feat_q", "state_map_features_q", "state_navigation_features_q"}
    for key in queues:
        assert bindings.outputs[key] is bindings.inputs[key]
        assert bindings.inputs[key].shape == pipeline.metadata.input_shapes[key]
