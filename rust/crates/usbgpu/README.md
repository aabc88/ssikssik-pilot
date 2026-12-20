# Native USB GPU runtime (in progress)

This crate ports project USB GPU policy and tinygrad's USB/AMD host runtime to
Rust. It is an intermediate foundation, not a complete runtime or device-test
candidate. See `docs/naver/rust-usbgpu-154.md` for responsibilities and evidence.
The native GPU probe now has a bounded source/emulator comparison; physical
GPU execution remains unvalidated. Issue 269 stages the genuine source-pinned
generic model and native companions, with ARM/QEMU admission and offline model
setup evidence in `docs/naver/rust-usbgpu-package-assets-269.md`.

Source families are explicit: the repository's tinygrad runtime and the pinned
Cinque v3 artifact's newer HCQ2 runtime have different graph representations.
The preserved implementation includes bridge, allocation, discovery, firmware,
AMD queues, HCQ2 loading/dispatch and worker/client code. Full pinned-model
numerical acceptance is unresolved: the current emulator run produced NaNs and
its source replay timed out. The native provider runs in Rust. When a catalog
requires the pinned Python provider, the launcher and drivingd both resolve
`openpilot/selfdrive/modeld/precompiled_worker.py` in the checkout, even when
`rust/bin` points into `rust/.runtime-packages/gen-*/rust/bin`. On AGNOS the
worker uses `/usr/local/venv/bin/python` when present. The model directory
supplies the catalog-pinned tinygrad runtime.

A missing Python worker at load or boot validation invalidates the validation
receipt. A matching rejection from an older boot with that exact error can
retry through normal delivery and validation on a subsequent boot. Preserve
the failure record and rejection marker until delivery finishes. A worker
path alone never proves that the model passed validation.

The tinygrad-derived code and generated register/C-layout data retain the MIT
notice in `LICENSE.tinygrad`. `assets/amd-metadata.json` records each original
source path and SHA-256. Regenerate/verify it with
`rust/tools/generate_usbgpu_amd_metadata.py`; this reads declarative syntax only.
The original generator records ROCm kernel-driver and linux-firmware revisions
in `tinygrad_repo/tinygrad/runtime/autogen/am/__init__.py`.

Firmware remains an external native dependency. Every loaded blob must match
the original pinned SHA-256 table. The issue 269 package includes the eight
matching AMD firmware files with their original linux-firmware notice; small
validation graphs remain outside the production package. The libusb ABI header
has separate LGPL terms and provenance in `native/README.md`.

The inherited stock-UAS stale result-window bug is intentionally corrected;
see `docs/naver/rust-usbgpu-uas-160.md`. All other stated comparisons are bounded
to their recorded scenarios and do not establish device timing or performance.
