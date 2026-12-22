//! Bounded host resume before model preparation. Never change the USB role,
//! reset the bus, flash the bridge, or accept a high-speed-only link.
use super::{pause, system::is_c3x, Paths};
use crate::Error;
use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

const HOST: &str = "sys/bus/platform/devices/a600000.ssusb";
const USB: &str = "sys/bus/usb/devices";

fn read(path: &Path) -> String {
    fs::read_to_string(path)
        .unwrap_or_default()
        .trim()
        .to_owned()
}

fn set_control(path: &Path, value: &str) -> io::Result<()> {
    // Escalation is restricted to the two fixed live sysfs attributes.
    if path == Path::new("/sys/bus/platform/devices/a600000.ssusb/power/control")
        || path == Path::new("/sys/bus/usb/devices/usb4/power/control")
    {
        let mut child = Command::new("sudo")
            .args(["-n", "tee"])
            .arg(path)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()?;
        let sent = child.stdin.take().unwrap().write_all(value.as_bytes());
        let status = child.wait()?;
        sent?;
        if !status.success() {
            return Err(io::Error::other("USB runtime power write failed"));
        }
    } else {
        fs::OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(path)?
            .write_all(value.as_bytes())?;
    }
    Ok(())
}

#[derive(Default)]
struct Awake(Vec<PathBuf>);

impl Awake {
    fn resume(&mut self, device: &Path) {
        let control = device.join("power/control");
        if read(&control) == "auto" {
            match set_control(&control, "on\n") {
                Ok(()) => self.0.push(control),
                Err(e) => eprintln!("eGPU: cannot wake {}: {e}", device.display()),
            }
        }
    }
}

impl Drop for Awake {
    fn drop(&mut self) {
        for path in self.0.iter().rev() {
            if read(path) == "on" {
                if let Err(e) = set_control(path, "auto\n") {
                    eprintln!("eGPU: cannot restore {}: {e}", path.display());
                }
            }
        }
    }
}

fn report(root: &Path) {
    for port in ["3-1", "4-1"] {
        let dev = root.join(USB).join(port);
        if dev.is_dir() {
            eprintln!(
                "eGPU: USB {port} {}:{} speed={} Mbps",
                read(&dev.join("idVendor")),
                read(&dev.join("idProduct")),
                read(&dev.join("speed"))
            );
        }
    }
}

pub(super) fn discover(
    paths: &Paths,
    stopped: &AtomicBool,
    mut present: impl FnMut() -> Result<bool, Error>,
) -> Result<bool, Error> {
    let root = &paths.system;
    if stopped.load(Ordering::Relaxed) {
        return Ok(false);
    }
    if present()? {
        return Ok(true);
    }
    if stopped.load(Ordering::Relaxed)
        || !root.join("AGNOS").is_file()
        || !is_c3x(&read(&root.join("sys/firmware/devicetree/base/model")))
        || read(&paths.data.join("params/d/UsbGpuHardwareSeen")) != "1"
    {
        return Ok(false);
    }
    let host = root.join(HOST);
    let hub = root.join(USB).join("usb4");
    let mut awake = Awake::default();
    // Verify topology rather than assuming bus 4 belongs to the external port.
    if let (Ok(parent), Ok(bus)) = (host.canonicalize(), hub.canonicalize()) {
        if bus.starts_with(&parent)
            && read(&hub.join("speed"))
                .parse::<u32>()
                .is_ok_and(|speed| speed >= 5000)
        {
            eprintln!(
                "eGPU: C3X host state={} hub={}",
                read(&host.join("power/runtime_status")),
                read(&hub.join("power/runtime_status"))
            );
            awake.resume(&host);
            awake.resume(&hub);
        }
    }
    for _ in 0..4 {
        pause(Duration::from_millis(500), stopped);
        if stopped.load(Ordering::Relaxed) {
            return Ok(false);
        }
        if present()? {
            eprintln!("eGPU: C3X SuperSpeed detected on retry");
            return Ok(true);
        }
    }
    report(root);
    eprintln!("eGPU: C3X SuperSpeed unavailable after host wake window");
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn setup() -> (tempfile::TempDir, Paths) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let paths = Paths {
            system: root.into(),
            data: root.into(),
            ..Paths::default()
        };
        fs::create_dir_all(root.join("sys/firmware/devicetree/base")).unwrap();
        fs::write(
            root.join("sys/firmware/devicetree/base/model"),
            b"comma tizi\0",
        )
        .unwrap();
        fs::write(root.join("AGNOS"), "").unwrap();
        fs::create_dir_all(root.join("params/d")).unwrap();
        fs::write(root.join("params/d/UsbGpuHardwareSeen"), "1").unwrap();
        let host = root.join(HOST);
        fs::create_dir_all(host.join("power")).unwrap();
        fs::create_dir_all(host.join("usb4/power")).unwrap();
        fs::create_dir_all(root.join(USB)).unwrap();
        symlink(host.join("usb4"), root.join(USB).join("usb4")).unwrap();
        fs::write(host.join("usb4/speed"), "5000\n").unwrap();
        fs::write(host.join("power/control"), "auto\n").unwrap();
        fs::write(host.join("usb4/power/control"), "auto\n").unwrap();
        (dir, paths)
    }

    #[test]
    fn late_device_and_probe_error_restore_power() {
        let (_dir, paths) = setup();
        let host = paths.system.join(HOST);
        for error in [false, true] {
            let mut calls = 0;
            let result = discover(&paths, &AtomicBool::new(false), || {
                calls += 1;
                if calls == 1 {
                    return Ok(false);
                }
                assert_eq!(read(&host.join("power/control")), "on");
                assert_eq!(read(&host.join("usb4/power/control")), "on");
                if error {
                    return Err(Error::Configuration("probe failed".into()));
                }
                Ok(true)
            });
            assert_eq!(calls, 2);
            assert_eq!(result.is_err(), error);
            if !error {
                assert!(result.unwrap());
            }
            assert_eq!(read(&host.join("power/control")), "auto");
            assert_eq!(read(&host.join("usb4/power/control")), "auto");
        }
    }

    #[test]
    fn missing_or_slow_device_stays_absent_and_existing_on_is_preserved() {
        let (_dir, paths) = setup();
        let host = paths.system.join(HOST);
        fs::write(host.join("power/control"), "on\n").unwrap();
        let mut calls = 0;
        assert!(!discover(&paths, &AtomicBool::new(false), || {
            calls += 1;
            Ok(false)
        })
        .unwrap());
        assert_eq!(calls, 5);
        assert_eq!(read(&host.join("power/control")), "on");
        assert_eq!(read(&host.join("usb4/power/control")), "auto");
    }

    #[test]
    fn skip_ready_cancelled_unknown_and_c4() {
        let (_dir, paths) = setup();
        assert!(!discover(&paths, &AtomicBool::new(true), || panic!()).unwrap());
        assert!(discover(&paths, &AtomicBool::new(false), || Ok(true)).unwrap());
        for (board, seen) in [("comma mici", "1"), ("comma tizi", "0")] {
            fs::write(
                paths.system.join("sys/firmware/devicetree/base/model"),
                board,
            )
            .unwrap();
            fs::write(paths.data.join("params/d/UsbGpuHardwareSeen"), seen).unwrap();
            let mut calls = 0;
            assert!(!discover(&paths, &AtomicBool::new(false), || {
                calls += 1;
                Ok(false)
            })
            .unwrap());
            assert_eq!(calls, 1);
        }
    }
}
