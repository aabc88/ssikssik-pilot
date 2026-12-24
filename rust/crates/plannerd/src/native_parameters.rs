use crate::{parameters::Parameters, Error};
use openpilot_params::Params;

pub struct RuntimeParameters(pub Params);

impl RuntimeParameters {
    fn optional_raw(&self, key: &str) -> Result<Option<Vec<u8>>, Error> {
        match self.0.get(key) {
            Ok(value) => Ok(value),
            Err(openpilot_params::Error::Io(_)) => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    fn raw(&self, key: &str) -> Result<Vec<u8>, Error> {
        Ok(self.optional_raw(key)?.unwrap_or_default())
    }

    pub fn car_params(&self) -> Result<Vec<u8>, Error> {
        self.raw("CarParams")
    }
}

pub fn integer(bytes: &[u8]) -> Result<i32, Error> {
    Ok(openpilot_beepd::integer(bytes)?)
}
pub fn float(bytes: &[u8]) -> Result<f64, Error> {
    Ok(openpilot_calibrationd::parameters::parse_float(bytes)?)
}

impl Parameters for RuntimeParameters {
    fn stopping_speed(&mut self) -> Result<f64, Error> {
        let observed = self.optional_raw("VEgoStopping")?;
        let value = openpilot_control_policy::stopping::speed(
            float(observed.as_deref().unwrap_or_default()).unwrap_or(f64::NAN),
        );
        if let Some(repair) = value.repair {
            stopping_repairs()
                .try_send((self.0.clone(), observed, repair))
                .ok();
        }
        Ok(value.meters_per_second)
    }
    // A stored value that is not a number reads as 0, like a missing one:
    // a single corrupt setting must not fail every planning cycle.
    fn integer(&mut self, key: &'static str) -> Result<i32, Error> {
        self.0
            .get_scalar_or_default(key, |bytes| integer(bytes).unwrap_or(0))
            .map_err(Error::from)
    }
    fn float(&mut self, key: &'static str) -> Result<f64, Error> {
        self.0
            .get_scalar_or_default(key, |bytes| float(bytes).unwrap_or(0.))
            .map_err(Error::from)
    }
    fn optional_integer(&mut self, key: &'static str) -> Result<Option<i32>, Error> {
        self.0
            .get_scalar_or_default(key, |bytes| {
                (!bytes.is_empty()).then(|| integer(bytes).ok()).flatten()
            })
            .map_err(Error::from)
    }
    fn optional_float(&mut self, key: &'static str) -> Result<Option<f64>, Error> {
        self.0
            .get_scalar_or_default(key, |bytes| {
                (!bytes.is_empty()).then(|| float(bytes).ok()).flatten()
            })
            .map_err(Error::from)
    }
    fn boolean(&mut self, key: &'static str) -> Result<bool, Error> {
        match self.0.get_bool(key) {
            Ok(value) => Ok(value),
            Err(openpilot_params::Error::Io(_)) => Ok(false),
            Err(error) => Err(error.into()),
        }
    }
    fn integer_or_default(&mut self, key: &'static str, default: i32) -> Result<i32, Error> {
        Ok(match self.optional_raw(key)? {
            Some(bytes) => std::str::from_utf8(&bytes)
                .ok()
                .and_then(|text| text.trim().parse::<i32>().ok())
                .unwrap_or(default),
            None => default,
        })
    }
    fn boolean_or_default(&mut self, key: &'static str, default: bool) -> Result<bool, Error> {
        Ok(match self.optional_raw(key)? {
            Some(bytes) if !bytes.is_empty() => bytes == b"1",
            _ => default,
        })
    }
}

// A bounded persistent worker keeps Params fsync and external-write repairs off
// the model cycle. A busy queue is retried on the next cycle while the bound is
// already enforced in memory.
type StoppingRepair = (Params, Option<Vec<u8>>, i32);

fn apply_stopping_repair((params, observed, value): StoppingRepair) {
    let _ = params.put_if_unchanged(
        "VEgoStopping",
        observed.as_deref(),
        value.to_string().as_bytes(),
    );
}

fn stopping_repairs() -> &'static std::sync::mpsc::SyncSender<StoppingRepair> {
    static WRITES: std::sync::OnceLock<std::sync::mpsc::SyncSender<StoppingRepair>> =
        std::sync::OnceLock::new();
    WRITES.get_or_init(|| {
        let (sender, receiver) = std::sync::mpsc::sync_channel::<StoppingRepair>(1);
        std::thread::Builder::new()
            .name("planner-params".into())
            .spawn(move || {
                while let Ok(repair) = receiver.recv() {
                    apply_stopping_repair(repair);
                }
            })
            .expect("planner Params repair worker");
        sender
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cached_numeric_settings_keep_prefixes_defaults_and_recent_writes() {
        let root = tempfile::tempdir().unwrap();
        let mut settings = RuntimeParameters(Params::open(root.path(), "d").unwrap());
        let key = "LongActuatorDelay";
        assert_eq!(settings.integer(key).unwrap(), 0);
        settings.0.put(key, b"  +22.5ms").unwrap();
        assert_eq!(settings.integer(key).unwrap(), 22);
        assert_eq!(settings.float(key).unwrap(), 22.5);
        let long = format!("{}32.5", " ".repeat(100));
        settings.0.put(key, long.as_bytes()).unwrap();
        assert_eq!(settings.integer(key).unwrap(), 32);
        assert_eq!(settings.float(key).unwrap(), 32.5);
        settings.0.put(key, b"corrupt").unwrap();
        assert_eq!(settings.integer(key).unwrap(), 0);
        assert_eq!(settings.float(key).unwrap(), 0.);
        assert!(settings.float("../LongActuatorDelay").is_err());
    }

    #[test]
    fn queued_repair_preserves_a_newer_valid_external_write() {
        let root = tempfile::tempdir().unwrap();
        let params = Params::open(root.path(), "stopping").unwrap();
        params.put("VEgoStopping", b"NaN").unwrap();
        let observed = params.get("VEgoStopping").unwrap();
        params.put("VEgoStopping", b"75").unwrap();
        apply_stopping_repair((params.clone(), observed, 50));
        assert_eq!(params.get("VEgoStopping").unwrap(), Some(b"75".to_vec()));
    }

    #[test]
    fn current_missing_and_invalid_values_are_still_repaired() {
        let root = tempfile::tempdir().unwrap();
        let params = Params::open(root.path(), "stopping").unwrap();
        apply_stopping_repair((params.clone(), None, 50));
        assert_eq!(params.get("VEgoStopping").unwrap(), Some(b"50".to_vec()));
        params.put("VEgoStopping", b"-10").unwrap();
        let observed = params.get("VEgoStopping").unwrap();
        apply_stopping_repair((params.clone(), observed, 10));
        assert_eq!(params.get("VEgoStopping").unwrap(), Some(b"10".to_vec()));
    }

    #[test]
    fn optional_reads_preserve_defaults_when_legacy_or_unset_keys_are_missing() {
        let root = tempfile::tempdir().unwrap();
        let mut settings = RuntimeParameters(Params::open(root.path(), "d").unwrap());
        settings.0.put("LeadAccelResponse", b"3").unwrap();
        settings.0.put("LeadAccelResponseTF2", b"1").unwrap();
        assert_eq!(
            settings.optional_integer("LeadAccelResponseTF1").unwrap(),
            None
        );
        assert_eq!(
            settings.optional_integer("LeadAccelResponseTF2").unwrap(),
            Some(1)
        );
        assert_eq!(settings.optional_float("CruiseMaxVals0").unwrap(), None);
        settings.0.put("CruiseMaxVals0", b"").unwrap();
        assert_eq!(settings.optional_float("CruiseMaxVals0").unwrap(), None);
        settings.0.put("CruiseMaxVals0", b"corrupt").unwrap();
        assert_eq!(settings.optional_float("CruiseMaxVals0").unwrap(), None);
        settings.0.put("CruiseMaxVals0", b"160").unwrap();
        assert_eq!(
            settings.optional_float("CruiseMaxVals0").unwrap(),
            Some(160.)
        );
        let mut planner = crate::carrot::CarrotPlanner::new(&mut settings).unwrap();
        for _ in 0..50 {
            planner.parameters_update(&mut settings).unwrap();
        }
        assert!((planner.acceleration(0.).unwrap() - 1.6).abs() < 1e-12);
        assert!((planner.acceleration(80. / 3.6).unwrap() - 0.8).abs() < 1e-12);
        for (key, value) in [("CruiseMaxVals0", b"240"), ("CruiseMaxVals4", b"110")] {
            settings.0.put(key, value).unwrap();
        }
        // The setting is polled once per 100-frame cycle.
        for _ in 0..100 {
            planner.parameters_update(&mut settings).unwrap();
        }
        assert!((planner.acceleration(0.).unwrap() - 2.4).abs() < 1e-12);
        assert!((planner.acceleration(80. / 3.6).unwrap() - 1.1).abs() < 1e-12);
        assert_eq!(planner.config.response_base, 3);
        assert_eq!(planner.config.stop_go_stop_strength, 5);
        assert_eq!(planner.config.stop_go_start_strength, 5);
    }

    #[test]
    fn boolean_and_defaulted_settings_handle_missing_empty_corrupt_and_valid_values() {
        let root = tempfile::tempdir().unwrap();
        let mut settings = RuntimeParameters(Params::open(root.path(), "defaults").unwrap());

        assert!(!settings.boolean("SmoothLeadStop").unwrap());
        assert_eq!(settings.integer_or_default("PaddleSignalPriority", 1).unwrap(), 1);
        assert!(settings.boolean_or_default("ClampEnable", true).unwrap());
        assert!(settings.boolean_or_default("LaneChangeIgnoreLead", true).unwrap());

        settings.0.put("PaddleSignalPriority", b"").unwrap();
        assert_eq!(settings.integer_or_default("PaddleSignalPriority", 1).unwrap(), 1);
        settings.0.put("PaddleSignalPriority", b"corrupt").unwrap();
        assert_eq!(settings.integer_or_default("PaddleSignalPriority", 1).unwrap(), 1);
        settings.0.put("PaddleSignalPriority", b" 2 \n").unwrap();
        assert_eq!(settings.integer_or_default("PaddleSignalPriority", 1).unwrap(), 2);
        settings.0.put("PaddleSignalPriority", b"0").unwrap();
        assert_eq!(settings.integer_or_default("PaddleSignalPriority", 1).unwrap(), 0);

        settings.0.put("ClampEnable", b"").unwrap();
        assert!(settings.boolean_or_default("ClampEnable", true).unwrap());
        settings.0.put("ClampEnable", b"0").unwrap();
        assert!(!settings.boolean_or_default("ClampEnable", true).unwrap());
        settings.0.put("ClampEnable", b"1").unwrap();
        assert!(settings.boolean_or_default("ClampEnable", false).unwrap());
        settings.0.put("ClampEnable", b"corrupt").unwrap();
        assert!(!settings.boolean_or_default("ClampEnable", true).unwrap());

        settings.0.put("SmoothLeadStop", b"1").unwrap();
        assert!(settings.boolean("SmoothLeadStop").unwrap());
        settings.0.put("SmoothLeadStop", b"0").unwrap();
        assert!(!settings.boolean("SmoothLeadStop").unwrap());
        assert!(settings.boolean("../SmoothLeadStop").is_err());
        assert!(settings.integer_or_default("../PaddleSignalPriority", 1).is_err());
        assert!(settings.boolean_or_default("../ClampEnable", true).is_err());
    }
}
