use crate::{io_policy::sudo_write, Error, Platform};

pub const CPU_STOCK_MAX_KHZ: &str = "1689600";
pub const GPU_STOCK_PWRLEVEL: &str = "1"; // 596 MHz

pub(crate) fn apply_stock_cpu_max_freq(
    platform: &mut impl Platform,
    policy: &str,
) -> Result<(), Error> {
    sudo_write(
        platform,
        &format!("/sys/devices/system/cpu/cpufreq/policy{policy}/scaling_max_freq"),
        CPU_STOCK_MAX_KHZ,
    )
}

pub(crate) fn apply_stock_gpu_pwrlevel(platform: &mut impl Platform) -> Result<(), Error> {
    // kgsl enforces min_pwrlevel <= max_pwrlevel on every write: raise max first.
    for (name, value) in [
        ("max_pwrlevel", GPU_STOCK_PWRLEVEL),
        ("min_pwrlevel", GPU_STOCK_PWRLEVEL),
        ("devfreq/governor", "performance"),
    ] {
        sudo_write(platform, &format!("/sys/class/kgsl/kgsl-3d0/{name}"), value)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AmplifierAction, Command, CommandOutput, HardwareControl};
    use std::{collections::HashMap, io};

    const POLICY0_SCALING_MAX: &str = "/sys/devices/system/cpu/cpufreq/policy0/scaling_max_freq";
    const POLICY4_SCALING_MAX: &str = "/sys/devices/system/cpu/cpufreq/policy4/scaling_max_freq";
    const POLICY0_GOV: &str = "/sys/devices/system/cpu/cpufreq/policy0/scaling_governor";
    const POLICY4_GOV: &str = "/sys/devices/system/cpu/cpufreq/policy4/scaling_governor";
    const KGSL_MIN: &str = "/sys/class/kgsl/kgsl-3d0/min_pwrlevel";
    const KGSL_MAX: &str = "/sys/class/kgsl/kgsl-3d0/max_pwrlevel";
    const KGSL_GOV: &str = "/sys/class/kgsl/kgsl-3d0/devfreq/governor";

    struct FakePlatform {
        files: HashMap<String, String>,
        writes: Vec<(String, String)>,
        kgsl_min: u32,
        kgsl_max: u32,
    }

    impl FakePlatform {
        fn standard() -> Self {
            let mut files = HashMap::new();
            files.insert("/proc/interrupts".into(), String::new());
            Self {
                files,
                writes: Vec::new(),
                kgsl_min: 0,
                kgsl_max: 0,
            }
        }

        fn kgsl_writes(&self) -> Vec<(&str, &str)> {
            self.writes
                .iter()
                .filter(|(path, _)| path.contains("kgsl-3d0"))
                .map(|(path, value)| (path.as_str(), value.as_str()))
                .collect()
        }

        fn last_write(&self, target: &str) -> Option<&str> {
            self.writes
                .iter()
                .rev()
                .find(|(path, _)| path == target)
                .map(|(_, value)| value.as_str())
        }
    }

    impl Platform for FakePlatform {
        fn read(&mut self, path: &str) -> Result<String, Error> {
            self.files
                .get(path)
                .cloned()
                .ok_or_else(|| Error::io(io::Error::from(io::ErrorKind::NotFound), path))
        }

        fn write(&mut self, path: &str, value: &str) -> Result<(), Error> {
            // Enforce the real kgsl kernel invariant: min_pwrlevel <= max_pwrlevel on every write.
            if path == KGSL_MIN {
                let next = value.parse::<u32>().unwrap();
                if next > self.kgsl_max {
                    return Err(Error::io(
                        io::Error::new(
                            io::ErrorKind::InvalidInput,
                            "min_pwrlevel exceeds max_pwrlevel",
                        ),
                        path,
                    ));
                }
                self.kgsl_min = next;
            } else if path == KGSL_MAX {
                let next = value.parse::<u32>().unwrap();
                if self.kgsl_min > next {
                    return Err(Error::io(
                        io::Error::new(
                            io::ErrorKind::InvalidInput,
                            "max_pwrlevel below min_pwrlevel",
                        ),
                        path,
                    ));
                }
                self.kgsl_max = next;
            }
            self.writes.push((path.into(), value.into()));
            Ok(())
        }

        fn command(&mut self, _command: &Command) -> Result<CommandOutput, Error> {
            Ok(CommandOutput {
                status: 0,
                stdout: Vec::new(),
            })
        }

        fn print(&mut self, _value: &str) -> Result<(), Error> {
            Ok(())
        }

        fn sleep(&mut self, _seconds: f64) -> Result<(), Error> {
            Ok(())
        }

        fn monotonic(&mut self) -> Result<f64, Error> {
            Ok(0.0)
        }

        fn touch(&mut self, _path: &str) -> Result<(), Error> {
            Ok(())
        }

        fn sync(&mut self) -> Result<(), Error> {
            Ok(())
        }

        fn c3x_lite(&mut self) -> Result<bool, Error> {
            Ok(false)
        }

        fn amplifier(&mut self, _action: AmplifierAction<'_>) -> Result<bool, Error> {
            Ok(true)
        }
    }

    #[test]
    fn driving_clocks_always_match_stock_openpilot() {
        let mut control = HardwareControl::board("mici");
        let mut platform = FakePlatform::standard();
        // Start from unlocked (0, 0) to prove stock (1, 1) writes max_pwrlevel before min_pwrlevel.
        platform.kgsl_min = 0;
        platform.kgsl_max = 0;

        control.set_power_save(&mut platform, false).unwrap();

        assert_eq!(platform.last_write(POLICY0_GOV), Some("performance"));
        assert_eq!(platform.last_write(POLICY4_GOV), Some("performance"));
        assert_eq!(
            platform.last_write(POLICY0_SCALING_MAX),
            Some(CPU_STOCK_MAX_KHZ)
        );
        assert_eq!(
            platform.last_write(POLICY4_SCALING_MAX),
            Some(CPU_STOCK_MAX_KHZ)
        );
        assert_eq!(
            platform.kgsl_writes(),
            vec![
                (KGSL_MAX, GPU_STOCK_PWRLEVEL),
                (KGSL_MIN, GPU_STOCK_PWRLEVEL),
                (KGSL_GOV, "performance"),
            ]
        );
    }

    #[test]
    fn set_power_save_leaves_clock_limits_alone_while_asleep() {
        let mut control = HardwareControl::board("mici");
        let mut platform = FakePlatform::standard();
        control.set_power_save(&mut platform, true).unwrap();
        assert_eq!(platform.last_write(POLICY0_GOV), Some("ondemand"));
        assert_eq!(platform.last_write(POLICY4_GOV), None);
        assert_eq!(platform.last_write(POLICY0_SCALING_MAX), None);
        assert_eq!(platform.last_write(POLICY4_SCALING_MAX), None);
        assert!(platform.kgsl_writes().is_empty());
    }
}
