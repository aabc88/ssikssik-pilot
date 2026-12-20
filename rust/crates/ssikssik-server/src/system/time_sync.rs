use super::{
    time_command::{Failure, Invocation},
    wifi::strip,
};
use crate::{Error, Value};
use chrono::Datelike;
use num_bigint::BigInt;
use num_traits::{Signed, ToPrimitive, Zero};
use openpilot_runtime_core::zone_file;
use std::{
    io,
    path::{Path, PathBuf},
    sync::Arc,
};

pub type CommandRecipient = dyn Fn(&Invocation) -> Result<(), Failure> + Send + Sync;

pub struct TimeSync {
    pub localtime: PathBuf,
    pub zoneinfo: PathBuf,
    pub now: Arc<dyn Fn() -> i64 + Send + Sync>,
    pub command: Arc<CommandRecipient>,
}

impl Default for TimeSync {
    fn default() -> Self {
        Self {
            localtime: "/data/etc/localtime".into(),
            zoneinfo: "/usr/share/zoneinfo".into(),
            now: Arc::new(|| chrono::Utc::now().timestamp()),
            command: Arc::new(super::time_command::run),
        }
    }
}

pub struct Request {
    pub epoch_ms: BigInt,
    pub timezone: String,
}

impl Request {
    pub fn parse(body: &Value) -> Result<Self, Error> {
        let Value::Object(_) = body else {
            return Err(Error::Source(format!(
                "'{}' object has no attribute 'get'",
                body.type_name()
            )));
        };
        let zone = body.get("timezone");
        let timezone = if !zone.truth() {
            "UTC".into()
        } else {
            let Value::Text(_) = zone else {
                return Err(Error::Source(format!(
                    "'{}' object has no attribute 'strip'",
                    zone.type_name()
                )));
            };
            let text = zone.string()?;
            if strip(&text).is_empty() {
                "UTC".into()
            } else {
                strip(&text).into()
            }
        };
        let epoch = body.get("epoch_ms");
        if !matches!(epoch, Value::Bool(_) | Value::Integer(_) | Value::Float(_)) {
            return Err(Error::Source("epoch_ms required".into()));
        }
        Ok(Self {
            epoch_ms: epoch.int()?,
            timezone,
        })
    }
}

impl TimeSync {
    pub fn sync(&self, request: &Request) -> Result<Value, Error> {
        self.sync_with(request, zone_file::replace)
    }

    fn sync_with(
        &self,
        request: &Request,
        replace: impl FnOnce(&Path, &Path) -> io::Result<()>,
    ) -> Result<Value, Error> {
        let mut target: BigInt = &request.epoch_ms / 1000;
        if request.epoch_ms.is_negative() && !(&request.epoch_ms % BigInt::from(1000)).is_zero() {
            target -= 1;
        }
        let server = (self.now)();
        let diff = &target - server;
        let timezone = strip(&request.timezone);
        let timezone = if timezone.is_empty() { "UTC" } else { timezone };
        let mut result = Value::object([
            ("ok", Value::Bool(true)),
            ("applied", Value::Bool(false)),
            ("server_epoch", Value::integer(server)),
            ("target_epoch", Value::Integer(target.clone())),
            ("diff_sec", Value::Integer(diff.clone())),
            ("timezone", Value::text(timezone)),
            ("threshold_sec", Value::integer(10)),
            ("steps", Value::Array(Vec::new())),
        ]);
        println!("[time_sync] request tz={timezone} target_epoch={target} server_epoch={server} diff_sec={diff}");
        let mut steps = Vec::new();
        match zone_file::install(&self.zoneinfo, &self.localtime, timezone, replace) {
            Ok(changed) => steps.push(Value::object([(
                "timezone",
                Value::text(if changed {
                    "installed"
                } else {
                    "already matched"
                }),
            )])),
            Err(error) => {
                return Self::failure(result, steps, Failure::Exit(error.to_string()), "timezone")
            }
        }
        if diff.abs() <= BigInt::from(10) {
            crate::json_fields::set(&mut result, "steps", Value::Array(steps))?;
            crate::json_fields::set(
                &mut result,
                "message",
                Value::text("skip: time diff within threshold"),
            )?;
            return Ok(result);
        }
        let epoch = target
            .to_i64()
            .ok_or_else(|| Error::Source("timestamp out of range for platform time_t".into()))?;
        let date = chrono::DateTime::from_timestamp(epoch, 0)
            .ok_or_else(|| Error::Source("timestamp out of range for platform time_t".into()))?;
        if !(1..=9999).contains(&date.year()) {
            return Err(Error::Source(format!(
                "year {} is out of range",
                date.year()
            )));
        }
        let command = format!("TZ=UTC sudo date -s '{}'", date.format("%Y-%m-%d %H:%M:%S"));
        steps.push(Value::object([("date_cmd", Value::text(&command))]));
        match (self.command)(&Invocation::Shell(command)) {
            Ok(()) => {
                crate::json_fields::set(&mut result, "steps", Value::Array(steps))?;
                crate::json_fields::set(&mut result, "applied", Value::Bool(true))?;
                crate::json_fields::set(&mut result, "message", Value::text("time updated"))?;
                crate::json_fields::set(
                    &mut result,
                    "server_epoch_after",
                    Value::integer((self.now)()),
                )?;
                Ok(result)
            }
            Err(error) => Self::failure(result, steps, error, "date"),
        }
    }

    fn failure(
        mut result: Value,
        steps: Vec<Value>,
        failure: Failure,
        operation: &str,
    ) -> Result<Value, Error> {
        match failure {
            Failure::Boundary(error) => Err(error),
            Failure::Exit(message) => {
                crate::json_fields::set(&mut result, "steps", Value::Array(steps))?;
                crate::json_fields::set(&mut result, "ok", Value::Bool(false))?;
                crate::json_fields::set(
                    &mut result,
                    "message",
                    Value::text(&format!("failed to set {operation}: {message}")),
                )?;
                Ok(result)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn browser_sync_validates_zone_before_setting_clock() {
        let tmp = tempfile::tempdir().unwrap();
        let service = TimeSync {
            zoneinfo: tmp.path().join("zones"),
            localtime: tmp.path().join("localtime"),
            now: Arc::new(|| 100),
            command: Arc::new(|_| panic!("must not change date")),
        };
        fs::create_dir(&service.zoneinfo).unwrap();
        let source = service.zoneinfo.join("UTC");
        fs::write(&source, b"TZifUTC").unwrap();
        std::os::unix::fs::symlink(&source, &service.localtime).unwrap();
        let req = Request {
            epoch_ms: 110000.into(),
            timezone: "UTC".into(),
        };
        let result = service
            .sync_with(&req, |zone, dest| {
                let tmp = dest.with_extension("tmp");
                fs::copy(zone, &tmp)?;
                fs::rename(tmp, dest)
            })
            .unwrap();
        assert!(result.get("ok").truth() && !result.get("applied").truth());
        assert!(!service.localtime.is_symlink());
        assert!(service
            .sync_with(&req, |_, _| panic!("already installed"))
            .unwrap()
            .get("ok")
            .truth());
        let invalid = Request {
            epoch_ms: 200000.into(),
            timezone: "../localtime".into(),
        };
        let result = service
            .sync_with(&invalid, |_, _| panic!("invalid path"))
            .unwrap();
        assert!(!result.get("ok").truth() && !result.get("applied").truth());
        assert_eq!(fs::read(&service.localtime).unwrap(), b"TZifUTC");
    }
}
