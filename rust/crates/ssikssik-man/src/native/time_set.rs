use crate::Error;
use chrono::{Datelike, TimeZone, Utc};
use openpilot_params::Params;
use openpilot_runtime_core::zone_file;
use std::{io, path::Path, process::Command};

pub fn set_time(epoch: i64, timezone: &str, params: &Params) -> Result<(), Error> {
    apply(
        epoch,
        timezone,
        params,
        Path::new("/data/etc/localtime"),
        Utc::now().timestamp_millis(),
        |dest, name| {
            zone_file::install(
                Path::new("/usr/share/zoneinfo"),
                dest,
                name,
                zone_file::replace,
            )
        },
        |date| {
            Command::new("date")
                .env("TZ", "UTC")
                .args(["-s", date])
                .status()?;
            Ok(())
        },
    )
}

fn apply(
    epoch: i64,
    timezone: &str,
    params: &Params,
    localtime: &Path,
    now_millis: i64,
    install: impl FnOnce(&Path, &str) -> io::Result<bool>,
    set_date: impl FnOnce(&str) -> io::Result<()>,
) -> Result<(), Error> {
    let new_time = Utc
        .timestamp_opt(epoch, 0)
        .single()
        .filter(|t| (1..=9999).contains(&t.year()))
        .ok_or(Error::Contract("epoch datetime range"))?;
    let close = now_millis.abs_diff(new_time.timestamp_millis()) < 10_000;
    if close
        && localtime
            .symlink_metadata()
            .is_ok_and(|m| m.is_file() && m.len() != 0)
    {
        return Ok(());
    }
    if let Err(error) = install(localtime, timezone) {
        eprintln!("ssikssik-man: timezone installation failed: {error}");
        return Ok(());
    }
    params.put("TimezoneName", timezone.as_bytes())?;
    params.put("TimezoneSource", b"app")?;
    if !close {
        set_date(&new_time.format("%Y-%m-%d %H:%M:%S").to_string())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn close_clock_migrates_link_but_skips_date_and_subsequent_writes() -> Result<(), Error> {
        let dir = tempfile::tempdir()?;
        let params = Params::open(dir.path(), "d")?;
        let dest = dir.path().join("localtime");
        let zone = dir.path().join("UTC");
        fs::write(&zone, b"TZifUTC")?;
        std::os::unix::fs::symlink(&zone, &dest)?;
        apply(
            0,
            "UTC",
            &params,
            &dest,
            9999,
            |dest, name| {
                zone_file::install(dir.path(), dest, name, |zone, dest| {
                    let tmp = dest.with_extension("tmp");
                    fs::copy(zone, &tmp)?;
                    fs::rename(tmp, dest)
                })
            },
            |_| panic!("nearby date"),
        )?;
        assert!(!dest.is_symlink());
        assert_eq!(params.get("TimezoneName")?, Some(b"UTC".to_vec()));
        assert_eq!(params.get("TimezoneSource")?, Some(b"app".to_vec()));
        apply(
            0,
            "UTC",
            &params,
            &dest,
            9999,
            |_, _| panic!("already installed"),
            |_| panic!("nearby date"),
        )?;
        Ok(())
    }

    #[test]
    fn failed_zone_update_preserves_params_and_skips_clock_change() -> Result<(), Error> {
        let dir = tempfile::tempdir()?;
        let params = Params::open(dir.path(), "d")?;
        let dest = dir.path().join("localtime");
        params.put("TimezoneSource", b"wifi")?;
        apply(
            0,
            "UTC",
            &params,
            &dest,
            10000,
            |_, _| Err(io::Error::other("replace failed")),
            |_| panic!("failed install"),
        )?;
        assert_eq!(params.get("TimezoneSource")?, Some(b"wifi".to_vec()));
        assert_eq!(params.get("TimezoneName")?, None);
        Ok(())
    }
}
