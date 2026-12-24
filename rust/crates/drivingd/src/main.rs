mod daemon;
mod process;

use openpilot_driving_modeld::Error;
use openpilot_logging::{
    log_site,
    producer::Factory,
    record::{Level, Record},
};
use std::{
    env,
    path::PathBuf,
    process::ExitCode,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};

pub struct Options {
    catalog: PathBuf,
    frames: Option<u64>,
    ssikssik: bool,
    check: bool,
}

fn options() -> Result<Option<Options>, Error> {
    let mut args = env::args_os().skip(1);
    let mut catalog = None;
    let mut frames = None;
    let mut ssikssik = false;
    let mut check = false;
    while let Some(arg) = args.next() {
        if arg == "--help" {
            println!("openpilot-driving-modeld --trusted-catalog PATH [--ssikssik] [--check] [--frames N]\n\nPATH names the trusted driving-models catalog. The ssikssik build selects\nits sibling for the frozen boot model. --check verifies that selection and\nits camera catalogs without opening camera, GPU, Params or Jetlink.");
            return Ok(None);
        } else if arg == "--ssikssik" && !ssikssik {
            ssikssik = true;
        } else if arg == "--check" && !check {
            check = true;
        } else if arg == "--trusted-catalog" && catalog.is_none() {
            catalog = Some(PathBuf::from(
                args.next().ok_or(Error::Contract("missing catalog path"))?,
            ));
        } else if arg == "--frames" && frames.is_none() {
            let count = args
                .next()
                .and_then(|value| value.to_str().and_then(|value| value.parse::<u64>().ok()))
                .filter(|count| *count > 0)
                .ok_or(Error::Contract("invalid frame count"))?;
            frames = Some(count);
        } else {
            return Err(Error::Contract("unknown or duplicate option; see --help"));
        }
    }
    if check && frames.is_some() {
        return Err(Error::Contract("--check does not run frames"));
    }
    Ok(Some(Options {
        catalog: catalog.ok_or(Error::Contract("--trusted-catalog is required"))?,
        frames,
        ssikssik: ssikssik || check || cfg!(feature = "ssikssik"),
        check,
    }))
}

fn main() -> ExitCode {
    match openpilot_managed_entry::runtime("openpilot.selfdrive.modeld.modeld", "modeld", || {
        options()
            .and_then(|options| options.map_or(Ok(()), run))
            .map_err(openpilot_managed_entry::StepError::raised)
    }) {
        Ok(_) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("modeld: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run(options: Options) -> Result<(), Error> {
    if options.check {
        use openpilot_driving_modeld::ssikssik;
        let model = ssikssik::selected()?;
        // Package verification checks both cameras. On AGNOS avoid loading
        // a second, unused graph while the manager freezes the selection.
        let device =
            std::fs::read_to_string("/sys/firmware/devicetree/base/model").unwrap_or_default();
        let board = device.trim_end_matches(['\0', '\n', '\r']);
        if !matches!(board, "comma mici" | "mici") {
            let standby = ssikssik::standby(model, [1928, 1208]);
            let c3x = ssikssik::load(&options.catalog, standby)?;
            let bundle = c3x.select(
                openpilot_model_runtime::catalog::Kind::Driving,
                [1928, 1208],
            )?;
            openpilot_model_runtime::qcom::QcomBundle::load(&bundle.directory)?;
            if matches!(board, "comma tizi" | "tizi") {
                println!("{} verified for C3X", standby.id);
                return Ok(());
            }
        }
        if model.id == "scarab" {
            ssikssik::load_scarab(&options.catalog)?;
            println!("scarab verified, pinned C4 graph");
            return Ok(());
        }
        let catalog = ssikssik::load(&options.catalog, model)?;
        let c4 = catalog.select(openpilot_model_runtime::catalog::Kind::Driving, [1344, 760])?;
        openpilot_model_runtime::qcom::QcomBundle::load(&c4.directory)?;
        println!("{} verified, {} bundles", model.id, catalog.bundles().len());
        return Ok(());
    }
    let mut logger = Factory::for_runtime()?.logger();
    logger.emit(
        log_site!(),
        Record::text(Level::Warning, "modeld init".into()),
    )?;
    process::configure()?;
    let stop = Arc::new(AtomicBool::new(false));
    let interrupted = Arc::new(AtomicBool::new(false));
    signal_hook::flag::register(signal_hook::consts::SIGINT, Arc::clone(&interrupted))?;
    signal_hook::flag::register(signal_hook::consts::SIGINT, Arc::clone(&stop))?;
    signal_hook::flag::register(signal_hook::consts::SIGTERM, Arc::clone(&stop))?;
    let config = daemon::Configuration {
        options,
        usb: openpilot_driving_modeld::usb_selection::Configuration::for_runtime(Arc::clone(
            &stop,
        ))?,
    };
    let result = daemon::run(config, &mut logger, &stop);
    if interrupted.load(Ordering::Relaxed) {
        logger.emit(
            log_site!(),
            Record::text(Level::Warning, "got SIGINT".into()),
        )?;
    }
    logger.close();
    result
}
