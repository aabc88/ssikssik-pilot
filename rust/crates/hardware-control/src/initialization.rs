use crate::{
    clock::{apply_stock_cpu_max_freq, apply_stock_gpu_pwrlevel},
    io_policy::{check_output, gpio_init, gpio_set, shell, strings, sudo_write},
    AmplifierAction, Command, Error, HardwareControl, Platform,
};

impl HardwareControl {
    pub fn set_power_save(
        &mut self,
        platform: &mut impl Platform,
        enabled: bool,
    ) -> Result<(), Error> {
        if self.model.is_none() {
            return Ok(());
        }
        if self.amplifier_enabled(platform)? {
            platform.amplifier(AmplifierAction::Shutdown(enabled))?;
            if !enabled {
                platform.amplifier(AmplifierAction::Initialize(
                    self.model.as_deref().unwrap_or(""),
                ))?;
            }
        }
        for core in 4..8 {
            sudo_write(
                platform,
                &format!("/sys/devices/system/cpu/cpu{core}/online"),
                if enabled { "0" } else { "1" },
            )?;
        }
        for policy in ["0", "4"] {
            if enabled && policy == "4" {
                continue;
            }
            sudo_write(
                platform,
                &format!("/sys/devices/system/cpu/cpufreq/policy{policy}/scaling_governor"),
                if enabled { "ondemand" } else { "performance" },
            )?;
            if !enabled {
                apply_stock_cpu_max_freq(platform, policy)?;
            }
        }
        if !enabled {
            apply_stock_gpu_pwrlevel(platform)?;
        }
        self.affine_irq(platform, 7, "kgsl-3d0")?;
        for action in [
            "a5",
            "cci",
            "cpas_camnoc",
            "cpas-cdm",
            "csid",
            "ife",
            "csid-lite",
            "ife-lite",
        ] {
            self.affine_irq(platform, 6, action)?;
        }
        Ok(())
    }

    pub fn initialize_hardware(&mut self, platform: &mut impl Platform) -> Result<(), Error> {
        if self.model.is_none() {
            return Ok(());
        }
        if self.amplifier_enabled(platform)? {
            platform.amplifier(AmplifierAction::Initialize(
                self.model.as_deref().unwrap_or(""),
            ))?;
        }
        shell(platform, "sudo chmod a+w /dev/kmsg")?;
        gpio_init(platform, 49, true)?;
        gpio_set(platform, 49, true)?;
        sudo_write(platform, "/proc/irq/default_smp_affinity", "f")?;
        self.affine_irq(platform, 1, "msm_vidc")?;
        self.affine_irq(platform, 1, "i2c_geni")?;
        // Keep touch/display IRQs off card's core5 and on an always-online little core.
        self.affine_irq(platform, 2, "fts_ts")?;
        self.affine_irq(platform, 2, "msm_drm")?;
        for (name, value) in [
            ("force_bus_on", "1"),
            ("force_clk_on", "1"),
            ("force_rail_on", "1"),
            ("idle_timer", "1000"),
            ("max_clock_mhz", "710"),
        ] {
            sudo_write(platform, &format!("/sys/class/kgsl/kgsl-3d0/{name}"), value)?;
        }
        apply_stock_gpu_pwrlevel(platform)?;
        for name in [
            "soc:qcom,cpubw",
            "soc:qcom,memlat-cpu0",
            "soc:qcom,memlat-cpu4",
        ] {
            sudo_write(
                platform,
                &format!("/sys/class/devfreq/{name}/governor"),
                "performance",
            )?;
        }
        sudo_write(platform, "/sys/kernel/debug/msm_vidc/clock_scaling", "N")?;
        sudo_write(
            platform,
            "/sys/kernel/debug/msm_vidc/disable_thermal_mitigation",
            "Y",
        )?;
        self.affine_irq(platform, 3, "spi_geni")?;
        match check_output(platform, &["pgrep", "-f", "spi0"]) {
            Ok(bytes) => {
                let pid =
                    String::from_utf8(bytes).map_err(|error| Error::Other(error.to_string()))?;
                let pid = pid.trim_matches(|c: char| {
                    c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c)
                });
                platform.command(&Command::Call(strings(&[
                    "sudo", "chrt", "-f", "-p", "1", pid,
                ])))?;
                platform.command(&Command::Call(strings(&[
                    "sudo", "taskset", "-pc", "3", pid,
                ])))?;
            }
            Err(error @ Error::Command { .. }) => platform.print(&error.to_string())?,
            Err(error) => return Err(error),
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CommandOutput, GPU_STOCK_PWRLEVEL};
    use std::{collections::HashMap, io};

    const KGSL_MIN: &str = "/sys/class/kgsl/kgsl-3d0/min_pwrlevel";
    const KGSL_MAX: &str = "/sys/class/kgsl/kgsl-3d0/max_pwrlevel";
    const KGSL_GOV: &str = "/sys/class/kgsl/kgsl-3d0/devfreq/governor";

    struct InitPlatform {
        files: HashMap<String, String>,
        writes: Vec<(String, String)>,
        kgsl_min: u32,
        kgsl_max: u32,
    }

    impl InitPlatform {
        fn new(kgsl_min: u32, kgsl_max: u32) -> Self {
            let mut files = HashMap::new();
            files.insert(
                "/proc/interrupts".into(),
                " 10: 0 msm_vidc\n 11: 0 i2c_geni\n 12: 0 fts_ts\n 13: 0 msm_drm\n 14: 0 spi_geni\n"
                    .into(),
            );
            files.insert("/sys/kernel/irq/10/actions".into(), "msm_vidc\n".into());
            files.insert("/sys/kernel/irq/11/actions".into(), "i2c_geni\n".into());
            files.insert("/sys/kernel/irq/12/actions".into(), "fts_ts\n".into());
            files.insert("/sys/kernel/irq/13/actions".into(), "msm_drm\n".into());
            files.insert("/sys/kernel/irq/14/actions".into(), "spi_geni\n".into());
            Self {
                files,
                writes: Vec::new(),
                kgsl_min,
                kgsl_max,
            }
        }
    }

    impl Platform for InitPlatform {
        fn read(&mut self, path: &str) -> Result<String, Error> {
            self.files
                .get(path)
                .cloned()
                .ok_or_else(|| Error::io(io::Error::from(io::ErrorKind::NotFound), path))
        }

        fn write(&mut self, path: &str, value: &str) -> Result<(), Error> {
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

        fn command(&mut self, command: &Command) -> Result<CommandOutput, Error> {
            match command {
                Command::Output(argv) if argv.first().map(String::as_str) == Some("pgrep") => {
                    Ok(CommandOutput {
                        status: 0,
                        stdout: b"42\n".to_vec(),
                    })
                }
                _ => Ok(CommandOutput {
                    status: 0,
                    stdout: Vec::new(),
                }),
            }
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
    fn initialize_hardware_places_touch_display_irqs_on_core_2_and_writes_kgsl_safely() {
        let mut control = HardwareControl::board("mici");
        // Start kgsl in unlocked (0, 0) to verify stock init writes max_pwrlevel before min_pwrlevel.
        let mut platform = InitPlatform::new(0, 0);

        control.initialize_hardware(&mut platform).unwrap();

        let irq_writes: Vec<(&str, &str)> = platform
            .writes
            .iter()
            .filter(|(path, _)| path.starts_with("/proc/irq/") && path.ends_with("/smp_affinity_list"))
            .map(|(path, value)| (path.as_str(), value.as_str()))
            .collect();
        assert_eq!(
            irq_writes,
            vec![
                ("/proc/irq/10/smp_affinity_list", "1"), // msm_vidc
                ("/proc/irq/11/smp_affinity_list", "1"), // i2c_geni
                ("/proc/irq/12/smp_affinity_list", "2"), // fts_ts (off core 5)
                ("/proc/irq/13/smp_affinity_list", "2"), // msm_drm (off core 5)
                ("/proc/irq/14/smp_affinity_list", "3"), // spi_geni
            ]
        );

        let kgsl_writes: Vec<(&str, &str)> = platform
            .writes
            .iter()
            .filter(|(path, _)| path.contains("kgsl-3d0"))
            .map(|(path, value)| (path.as_str(), value.as_str()))
            .collect();
        assert_eq!(
            kgsl_writes,
            vec![
                ("/sys/class/kgsl/kgsl-3d0/force_bus_on", "1"),
                ("/sys/class/kgsl/kgsl-3d0/force_clk_on", "1"),
                ("/sys/class/kgsl/kgsl-3d0/force_rail_on", "1"),
                ("/sys/class/kgsl/kgsl-3d0/idle_timer", "1000"),
                ("/sys/class/kgsl/kgsl-3d0/max_clock_mhz", "710"),
                (KGSL_MAX, GPU_STOCK_PWRLEVEL),
                (KGSL_MIN, GPU_STOCK_PWRLEVEL),
                (KGSL_GOV, "performance"),
            ]
        );
    }
}
