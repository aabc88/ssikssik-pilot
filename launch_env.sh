#!/usr/bin/env bash

export OMP_NUM_THREADS=1
export MKL_NUM_THREADS=1
export NUMEXPR_NUM_THREADS=1
export OPENBLAS_NUM_THREADS=1
export VECLIB_MAXIMUM_THREADS=1

# models get lower priority than ui
# - ui is ~5ms
# - modeld is 20ms
# - DM is 10ms
# in order to run ui at 60fps (16.67ms), we need to allow
# it to preempt the model workloads. we have enough
# headroom for this until ui is moved to the CPU.
export QCOM_PRIORITY=12

# C4 keeps the ssikssik bt2 boot and system images with official firmware.
agnos_for_board() {
  case "${1#comma }" in
    mici|c4) AGNOS_VERSION=20.8; AGNOS_MANIFEST=agnos.json ;;
    tizi|c3x) AGNOS_VERSION=20.8-carrot-bt1; AGNOS_MANIFEST=agnos-carrot.json ;;
    tici|c3) AGNOS_VERSION=19.8-carrot-bt1; AGNOS_MANIFEST=agnos-tici.json ;;
    *)
      # Older updaters use the version comparison before selecting an image.
      AGNOS_MANIFEST=""
      AGNOS_VERSION=""
      if [[ -r /VERSION ]]; then
        AGNOS_VERSION="$(< /VERSION)"
      fi
      ;;
  esac
  export AGNOS_VERSION AGNOS_MANIFEST
}

agnos_model_file=/sys/firmware/devicetree/base/model
agnos_model=""
if [[ -r "$agnos_model_file" ]]; then
  agnos_model="$(tr -d '\000\r\n' < "$agnos_model_file" | tr '[:upper:]' '[:lower:]')"
fi
agnos_for_board "$agnos_model"
unset agnos_model agnos_model_file

export STAGING_ROOT="/data/safe_staging"
