//! Offline package check. Never run the launcher, GPU, Params or a hardware service.
use openpilot_model_runtime::{
    catalog::{Catalog, Kind},
    qcom::QcomBundle,
};
use openpilot_plannerd::solver::{Acados, Kind as Solver};
use std::{env, error::Error, fs, path::PathBuf, process::Command};

fn main() -> Result<(), Box<dyn Error>> {
    let root =
        PathBuf::from(env::args_os().nth(1).ok_or("missing package directory")?).canonicalize()?;
    let bin = root.join("rust/bin");
    for name in ["card-numerics", "controlsd-numerics"] {
        openpilot_control_policy::numerics::Numerics::load(&bin.join(name))?;
    }
    openpilot_radarcan::numerics::Numerics::load(&bin.join("radarcan-numerics"))?;
    openpilot_torqued::numerics::Numerics::load(&bin.join("torqued-numerics"))?;
    for kind in [Solver::Longitudinal, Solver::Lateral] {
        Acados::load(&bin.join("plannerd-acados"), kind)?;
    }
    println!("4 numerical libraries and both acados solvers loaded");
    let driver = Catalog::load(&bin.join("driver-models"))?;
    for camera in [[1344, 760], [1928, 1208]] {
        QcomBundle::load(&driver.select(Kind::Driver, camera)?.directory)?;
    }
    let boot = fs::read_to_string("/proc/sys/kernel/random/boot_id")?;
    let mut profiles = vec![None, Some("cd210"), Some("cheddar"), Some("dtr6")];
    if bin.join("driving-models-scarab").exists() {
        profiles.push(Some("scarab"));
    }
    if bin.join("driving-models-k-model").exists() {
        profiles.push(Some("k-model"));
    }
    for id in profiles {
        let store = tempfile::tempdir()?;
        if let Some(id) = id {
            fs::write(
                store.path().join("internal-selection.json"),
                serde_json::json!({"selected":id}).to_string(),
            )?;
        }
        openpilot_manager::internal_model::freeze(&bin, store.path(), boot.trim())?;
        if !Command::new(bin.join("openpilot-driving-modeld"))
            .env("CARROT_BIG_MODEL_DIR", store.path())
            .args(["--check", "--trusted-catalog"])
            .arg(bin.join("driving-models"))
            .status()?
            .success()
        {
            return Err("driving model verification failed".into());
        }
    }
    Ok(())
}
