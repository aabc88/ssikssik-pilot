//! Temporary comma four (mici) CPU/GPU clock unlock with boot fan and thermal cap.
//!
//! Mirrors `openpilot/system/hardware/tici/build_clocks.py` natively in Rust across
//! normal boot (`ready`), update activation (`overlay::activate`), and on-device Rust
//! builds (`openpilot-launch --boot-clocks`), restoring before `openpilot-hardwared` runs.
use super::Paths;
use std::{
    env,
    fs::{self, File},
    io::{self, ErrorKind, Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Condvar, Mutex,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

const FAN_GPIO_DIR: &str = "/sys/class/gpio/gpio49/direction";
const FAN_GPIO_VAL: &str = "/sys/class/gpio/gpio49/value";
const KGSL_MIN: &str = "/sys/class/kgsl/kgsl-3d0/min_pwrlevel";
const KGSL_MAX: &str = "/sys/class/kgsl/kgsl-3d0/max_pwrlevel";
const KGSL_GOV: &str = "/sys/class/kgsl/kgsl-3d0/devfreq/governor";

const CPU_THERMAL_CAP_ON_TEMP: f32 = 80.0;
const CPU_THERMAL_CAP_OFF_TEMP: f32 = 70.0;
const CPU_THERMAL_CAP_KHZ: &str = "1689600";
const CPU_BIG_MID_MAX_KHZ: u32 = 2_227_200;
const GPU_UNLOCK_PWRLEVEL: &str = "0";
const GPU_THERMAL_CAP_PWRLEVEL: &str = "1";
const GPU_GOVERNOR_FIXED: &str = "performance";
const GPU_GOVERNOR_AUTO: &str = "msm-adreno-tz";

const CPU_CLOCK_MODE_STOCK: i32 = 0;
const CPU_CLOCK_MODE_2_2GHZ: i32 = 1;
const CPU_CLOCK_MODE_UNLOCK: i32 = 2;
const GPU_CLOCK_MODE_STOCK: i32 = 0;
const GPU_CLOCK_MODE_AUTO: i32 = 1;
const GPU_CLOCK_MODE_UNLOCK: i32 = 2;

/// Matches `ThermalConfig` CPU, GPU, memory, and PMIC zones on comma four (`mici`).
const THERMAL_ZONE_NAMES: [&str; 13] = [
    "cpu0-silver-usr",
    "cpu1-silver-usr",
    "cpu2-silver-usr",
    "cpu3-silver-usr",
    "cpu0-gold-usr",
    "cpu1-gold-usr",
    "cpu2-gold-usr",
    "cpu3-gold-usr",
    "gpu0-usr",
    "gpu1-usr",
    "ddr-usr",
    "pm8998_tz",
    "pm8005_tz",
];

trait ClockSys {
    fn is_mici(&self) -> bool;
    fn read(&self, path: &str) -> io::Result<String>;
    fn read_direct(&self, path: &str) -> io::Result<String> {
        self.read(path)
    }
    fn write(&mut self, path: &str, value: &str) -> io::Result<()>;
    fn read_thermal_max_c(&mut self) -> Option<f32>;
}

struct LinuxClockSys {
    system_root: PathBuf,
    zone_paths: Option<Vec<PathBuf>>,
}

impl LinuxClockSys {
    fn new(system_root: PathBuf) -> Self {
        Self {
            system_root,
            zone_paths: None,
        }
    }

    fn resolve(&self, path: &str) -> PathBuf {
        self.system_root.join(path.trim_start_matches('/'))
    }

    fn discover_zones(&mut self) -> &[PathBuf] {
        if self.zone_paths.is_none() {
            let thermal_root = self.resolve("/sys/devices/virtual/thermal");
            let mut by_name = std::collections::BTreeMap::new();
            if let Ok(entries) = fs::read_dir(&thermal_root) {
                for entry in entries.flatten() {
                    let name = entry.file_name();
                    let Some(name_str) = name.to_str() else {
                        continue;
                    };
                    if !name_str.starts_with("thermal_zone") {
                        continue;
                    }
                    let zone_dir = entry.path();
                    if let Ok(zone_type) = fs::read_to_string(zone_dir.join("type")) {
                        by_name.insert(zone_type.trim().to_owned(), zone_dir.join("temp"));
                    }
                }
            }
            let mut resolved = Vec::with_capacity(THERMAL_ZONE_NAMES.len());
            for expected in THERMAL_ZONE_NAMES {
                if let Some(temp_path) = by_name.get(expected) {
                    resolved.push(temp_path.clone());
                } else {
                    // Missing any required zone -> leave empty so thermal_cap fails closed.
                    resolved.clear();
                    break;
                }
            }
            self.zone_paths = Some(resolved);
        }
        self.zone_paths.as_deref().unwrap_or(&[])
    }
}

impl ClockSys for LinuxClockSys {
    fn is_mici(&self) -> bool {
        if !self.resolve("/AGNOS").is_file() {
            return false;
        }
        fs::read(self.resolve("/sys/firmware/devicetree/base/model"))
            .ok()
            .is_some_and(|bytes| bytes.windows(b"comma mici".len()).any(|w| w == b"comma mici"))
    }

    fn read_direct(&self, path: &str) -> io::Result<String> {
        fs::read_to_string(self.resolve(path))
    }

    fn read(&self, path: &str) -> io::Result<String> {
        let target = self.resolve(path);
        match fs::read_to_string(&target) {
            Ok(text) => Ok(text),
            Err(err) if err.kind() == ErrorKind::PermissionDenied && self.system_root == Path::new("/") => {
                let output = Command::new("sudo")
                    .args(["-n", "cat", path])
                    .output()?;
                if output.status.success() {
                    String::from_utf8(output.stdout)
                        .map_err(|_| io::Error::new(ErrorKind::InvalidData, "non-UTF8 sysfs value"))
                } else {
                    Err(err)
                }
            }
            Err(err) => Err(err),
        }
    }

    fn write(&mut self, path: &str, value: &str) -> io::Result<()> {
        let target = self.resolve(path);
        match write_sysfs_direct(&target, value) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == ErrorKind::PermissionDenied && self.system_root == Path::new("/") => {
                let _ = Command::new("sudo")
                    .args(["-n", "chmod", "a+w", path])
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
                match write_sysfs_direct(&target, value) {
                    Ok(()) => Ok(()),
                    Err(err) if err.kind() == ErrorKind::PermissionDenied => {
                        let mut child = Command::new("sudo")
                            .args(["-n", "tee", path])
                            .stdin(Stdio::piped())
                            .stdout(Stdio::null())
                            .stderr(Stdio::null())
                            .spawn()?;
                        if let Some(mut stdin) = child.stdin.take() {
                            stdin.write_all(value.as_bytes())?;
                        }
                        let status = child.wait()?;
                        if status.success() {
                            Ok(())
                        } else {
                            Err(err)
                        }
                    }
                    Err(err) => Err(err),
                }
            }
            Err(err) => Err(err),
        }
    }

    fn read_thermal_max_c(&mut self) -> Option<f32> {
        let paths = self.discover_zones();
        if paths.len() != THERMAL_ZONE_NAMES.len() {
            return None;
        }
        let mut max_temp = f32::NEG_INFINITY;
        for temp_path in paths {
            let text = fs::read_to_string(temp_path).ok()?;
            let milli: i64 = text.trim().parse().ok()?;
            let temp_c = (milli as f32) / 1000.0;
            if !temp_c.is_finite() || temp_c <= 0.0 {
                return None;
            }
            if temp_c > max_temp {
                max_temp = temp_c;
            }
        }
        max_temp.is_finite().then_some(max_temp)
    }
}

fn write_sysfs_direct(target: &Path, value: &str) -> io::Result<()> {
    let mut file = File::create(target)?;
    file.write_all(value.as_bytes())
}

fn next_cpu_thermal_cap(capped: bool, max_temp_c: f32) -> bool {
    if !max_temp_c.is_finite() || max_temp_c >= CPU_THERMAL_CAP_ON_TEMP {
        return true;
    }
    if max_temp_c <= CPU_THERMAL_CAP_OFF_TEMP {
        return false;
    }
    capped
}

fn thermal_cap(sys: &mut impl ClockSys, capped: bool) -> bool {
    match sys.read_thermal_max_c() {
        Some(max_temp_c) if max_temp_c > 0.0 => next_cpu_thermal_cap(capped, max_temp_c),
        _ => true,
    }
}

fn saved_mode(params_d: &Path, key: &str) -> i32 {
    fs::read_to_string(params_d.join(key))
        .ok()
        .and_then(|s| s.trim().parse::<i32>().ok())
        .filter(|mode| matches!(mode, 0..=2))
        .unwrap_or(0)
}

fn read_cpu_target_freq(sys: &impl ClockSys, policy: &str, max_khz: Option<u32>) -> Option<String> {
    if let Some(limit) = max_khz {
        if let Ok(available) = sys.read(&format!(
            "/sys/devices/system/cpu/cpufreq/policy{policy}/scaling_available_frequencies"
        )) {
            if let Some(best) = available
                .split_whitespace()
                .filter_map(|tok| tok.parse::<u32>().ok())
                .filter(|&freq| freq <= limit)
                .max()
            {
                return Some(best.to_string());
            }
        }
    }
    if let Ok(hw_text) = sys.read(&format!(
        "/sys/devices/system/cpu/cpufreq/policy{policy}/cpuinfo_max_freq"
    )) {
        if let Ok(hw_max) = hw_text.trim().parse::<u32>() {
            let target = max_khz.map_or(hw_max, |limit| hw_max.min(limit));
            return Some(target.to_string());
        }
    }
    max_khz.map(|limit| limit.to_string())
}

fn apply_cpu_max_freq(
    sys: &mut impl ClockSys,
    policy: &str,
    thermal_capped: bool,
    cpu_mode: i32,
) -> io::Result<()> {
    let effective = if thermal_capped {
        CPU_CLOCK_MODE_STOCK
    } else if matches!(cpu_mode, 0..=2) {
        cpu_mode
    } else {
        CPU_CLOCK_MODE_STOCK
    };
    let freq = match effective {
        CPU_CLOCK_MODE_2_2GHZ => {
            let limit = (policy == "4").then_some(CPU_BIG_MID_MAX_KHZ);
            read_cpu_target_freq(sys, policy, limit)
        }
        CPU_CLOCK_MODE_UNLOCK => read_cpu_target_freq(sys, policy, None),
        _ => Some(CPU_THERMAL_CAP_KHZ.to_owned()),
    };
    if let Some(freq) = freq {
        sys.write(
            &format!("/sys/devices/system/cpu/cpufreq/policy{policy}/scaling_max_freq"),
            &freq,
        )?;
    }
    Ok(())
}

fn apply_gpu_pwrlevel(
    sys: &mut impl ClockSys,
    thermal_capped: bool,
    gpu_mode: i32,
) -> io::Result<()> {
    let effective = if thermal_capped {
        GPU_CLOCK_MODE_STOCK
    } else if matches!(gpu_mode, 0..=2) {
        gpu_mode
    } else {
        GPU_CLOCK_MODE_STOCK
    };
    // kgsl enforces min_pwrlevel <= max_pwrlevel on every write.
    match effective {
        GPU_CLOCK_MODE_UNLOCK => {
            sys.write(KGSL_MIN, GPU_UNLOCK_PWRLEVEL)?;
            sys.write(KGSL_MAX, GPU_UNLOCK_PWRLEVEL)?;
            sys.write(KGSL_GOV, GPU_GOVERNOR_FIXED)
        }
        GPU_CLOCK_MODE_AUTO => {
            sys.write(KGSL_MIN, GPU_UNLOCK_PWRLEVEL)?;
            sys.write(KGSL_MAX, GPU_THERMAL_CAP_PWRLEVEL)?;
            sys.write(KGSL_GOV, GPU_GOVERNOR_AUTO)
        }
        _ => {
            sys.write(KGSL_MAX, GPU_THERMAL_CAP_PWRLEVEL)?;
            sys.write(KGSL_MIN, GPU_THERMAL_CAP_PWRLEVEL)?;
            sys.write(KGSL_GOV, GPU_GOVERNOR_FIXED)
        }
    }
}

fn prepare_big_cores_and_governors(sys: &mut impl ClockSys) {
    // Avoid privileged writes for cores already online and governors already
    // configured. A failed direct read always falls back to the original write.
    let mut ensure = |path: &str, value: &str| {
        if !sys.read_direct(path).is_ok_and(|v| v.trim() == value) {
            let _ = sys.write(path, value);
        }
    };
    for core in 4..8 {
        ensure(&format!("/sys/devices/system/cpu/cpu{core}/online"), "1");
    }
    for policy in ["0", "4"] {
        ensure(
            &format!("/sys/devices/system/cpu/cpufreq/policy{policy}/scaling_governor"),
            "performance",
        );
    }
}

fn apply_clock_modes(
    sys: &mut impl ClockSys,
    cpu_mode: i32,
    gpu_mode: i32,
    thermal_capped: bool,
) -> io::Result<()> {
    let mut first_error = None;
    for policy in ["0", "4"] {
        if let Err(err) = apply_cpu_max_freq(sys, policy, thermal_capped, cpu_mode) {
            first_error.get_or_insert(err);
        }
    }
    if let Err(err) = apply_gpu_pwrlevel(sys, thermal_capped, gpu_mode) {
        return Err(first_error.unwrap_or(err));
    }
    match first_error {
        Some(err) => Err(err),
        None => Ok(()),
    }
}

struct BootFanState {
    restore: Option<&'static str>,
    enabled: bool,
}

fn enable_boot_fan(sys: &mut impl ClockSys) -> BootFanState {
    let mut restore = None;
    let mut enabled = false;
    let result = (|| -> io::Result<()> {
        let previous = sys.read(FAN_GPIO_DIR)?;
        restore = match previous.trim() {
            "in" => Some("in"),
            "out" => match sys.read(FAN_GPIO_VAL)?.trim() {
                "0" => Some("low"),
                "1" => Some("high"),
                other => {
                    return Err(io::Error::new(
                        ErrorKind::InvalidData,
                        format!("unknown GPIO value {other:?}"),
                    ))
                }
            },
            other => {
                return Err(io::Error::new(
                    ErrorKind::InvalidData,
                    format!("unknown GPIO direction {other:?}"),
                ))
            }
        };
        // Select output-high atomically without pulsing low.
        sys.write(FAN_GPIO_DIR, "high")?;
        enabled =
            sys.read(FAN_GPIO_DIR)?.trim() == "out" && sys.read(FAN_GPIO_VAL)?.trim() == "1";
        if !enabled {
            eprintln!("Boot fan request did not latch");
        }
        Ok(())
    })();
    if let Err(err) = result {
        eprintln!("Boot fan request unavailable: {err}");
    }
    BootFanState { restore, enabled }
}

fn restore_boot_fan(sys: &mut impl ClockSys, state: BootFanState) {
    if let Some(restore) = state.restore {
        if let Err(err) = sys.write(FAN_GPIO_DIR, restore) {
            eprintln!("Could not restore boot fan GPIO: {err}");
        }
    }
}

fn monitor<F>(sys: &mut impl ClockSys, params_d: &Path, mut finished: F)
where
    F: FnMut(Duration) -> bool,
{
    if !sys.is_mici() || finished(Duration::ZERO) {
        return;
    }
    let started = Instant::now();
    let fan = enable_boot_fan(sys);
    prepare_big_cores_and_governors(sys);
    let mut capped: Option<bool> = None;
    let mut last_error: Option<String> = None;
    loop {
        let new_cap = !fan.enabled || thermal_cap(sys, capped != Some(false));
        if Some(new_cap) != capped {
            match apply_clock_modes(sys, CPU_CLOCK_MODE_UNLOCK, GPU_CLOCK_MODE_UNLOCK, new_cap) {
                Ok(()) => {
                    let elapsed = started.elapsed().as_millis();
                    let readback = |path: &str| {
                        sys.read_direct(path)
                            .ok()
                            .and_then(|s| s.trim().parse::<u32>().ok())
                    };
                    eprintln!(
                        "boot clocks: elapsed_ms={elapsed} fan={} capped={new_cap} cpu0_max_khz={:?} cpu4_max_khz={:?} gpu_max_pwrlevel={:?}",
                        fan.enabled,
                        readback("/sys/devices/system/cpu/cpufreq/policy0/scaling_max_freq"),
                        readback("/sys/devices/system/cpu/cpufreq/policy4/scaling_max_freq"),
                        readback(KGSL_MAX),
                    );
                    capped = Some(new_cap);
                    last_error = None;
                }
                Err(err) => {
                    let msg = err.to_string();
                    if last_error.as_deref() != Some(msg.as_str()) {
                        eprintln!("Boot clock setting unavailable: {msg}");
                    }
                    capped = None;
                    last_error = Some(msg);
                }
            }
        }
        if finished(Duration::from_secs(1)) {
            break;
        }
    }
    let restore_cap = thermal_cap(sys, capped != Some(false));
    if let Err(err) = apply_clock_modes(
        sys,
        saved_mode(params_d, "CpuClockMode"),
        saved_mode(params_d, "GpuClockMode"),
        restore_cap,
    ) {
        eprintln!("Could not restore all boot clock settings: {err}");
    }
    restore_boot_fan(sys, fan);
}

/// RAII guard running the boot clock & fan monitor in a background thread.
pub(super) struct BootClocksGuard {
    state: Arc<(Mutex<bool>, Condvar)>,
    worker: Option<JoinHandle<()>>,
}

impl BootClocksGuard {
    pub(super) fn start(paths: &Paths) -> Self {
        let state = Arc::new((Mutex::new(false), Condvar::new()));
        if env::var("SSIKSSIK_NO_BOOT_CLOCKS").as_deref() == Ok("1") {
            return Self {
                state,
                worker: None,
            };
        }
        let system_root = paths.system.clone();
        let params_d = env::var_os("PARAMS_ROOT")
            .map(PathBuf::from)
            .unwrap_or_else(|| paths.data.join("params"))
            .join("d");
        let thread_state = Arc::clone(&state);
        let worker = thread::Builder::new()
            .name("boot-clocks".into())
            .spawn(move || {
                let mut sys = LinuxClockSys::new(system_root);
                monitor(&mut sys, &params_d, |timeout| {
                    wait_flag(&thread_state, timeout)
                });
            })
            .ok();
        Self { state, worker }
    }
}

impl Drop for BootClocksGuard {
    fn drop(&mut self) {
        {
            let mut done = self.state.0.lock().unwrap_or_else(|e| e.into_inner());
            *done = true;
        }
        self.state.1.notify_all();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn wait_flag(state: &(Mutex<bool>, Condvar), timeout: Duration) -> bool {
    let mut done = state.0.lock().unwrap_or_else(|e| e.into_inner());
    if *done || timeout.is_zero() {
        return *done;
    }
    let deadline = Instant::now() + timeout;
    while !*done {
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            break;
        };
        let (guard, result) = state
            .1
            .wait_timeout(done, remaining)
            .unwrap_or_else(|e| e.into_inner());
        done = guard;
        if result.timed_out() {
            break;
        }
    }
    *done
}

/// CLI entrypoint (`openpilot-launch --boot-clocks`) for on-device Rust builds.
/// Restores clocks and fan GPIO immediately when stdin reaches EOF or on SIGINT/SIGTERM.
pub(super) fn run_cli(paths: &Paths) -> Result<(), crate::Error> {
    if env::var("SSIKSSIK_NO_BOOT_CLOCKS").as_deref() == Ok("1") {
        return Ok(());
    }
    let stopped = Arc::new(AtomicBool::new(false));
    let mut registrations = Vec::new();
    for signal in [signal_hook::consts::SIGINT, signal_hook::consts::SIGTERM] {
        registrations.push(signal_hook::flag::register(signal, Arc::clone(&stopped))?);
    }
    let state = Arc::new((Mutex::new(false), Condvar::new()));
    let stdin_state = Arc::clone(&state);
    let _stdin_watcher = thread::Builder::new()
        .name("boot-clocks-stdin".into())
        .spawn(move || {
            let mut stdin = io::stdin();
            let mut buf = [0u8; 64];
            loop {
                match stdin.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => continue,
                }
            }
            {
                let mut done = stdin_state.0.lock().unwrap_or_else(|e| e.into_inner());
                *done = true;
            }
            stdin_state.1.notify_all();
        });
    let params_d = env::var_os("PARAMS_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| paths.data.join("params"))
        .join("d");
    let mut sys = LinuxClockSys::new(paths.system.clone());
    monitor(&mut sys, &params_d, |timeout| {
        if stopped.load(Ordering::Relaxed) {
            return true;
        }
        if timeout.is_zero() {
            return *state.0.lock().unwrap_or_else(|e| e.into_inner());
        }
        // Poll signals cleanly at 50ms intervals while also waking instantly on stdin EOF.
        let deadline = Instant::now() + timeout;
        loop {
            if stopped.load(Ordering::Relaxed) {
                return true;
            }
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return false;
            };
            let slice = remaining.min(Duration::from_millis(50));
            if wait_flag(&state, slice) {
                return true;
            }
        }
    });
    for reg in registrations {
        signal_hook::low_level::unregister(reg);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{BTreeMap, VecDeque};

    struct FakeSys {
        mici: bool,
        files: BTreeMap<String, String>,
        writes: Vec<(String, String)>,
        fail_writes: BTreeMap<String, VecDeque<Option<io::ErrorKind>>>,
        temps: VecDeque<Option<f32>>,
        fan_latches: bool,
        kgsl_min: i32,
        kgsl_max: i32,
    }

    impl FakeSys {
        fn mici(temps: impl IntoIterator<Item = Option<f32>>) -> Self {
            let mut files = BTreeMap::new();
            files.insert(FAN_GPIO_DIR.into(), "in\n".into());
            files.insert(FAN_GPIO_VAL.into(), "0\n".into());
            files.insert(
                "/sys/devices/system/cpu/cpufreq/policy0/cpuinfo_max_freq".into(),
                "1766400\n".into(),
            );
            files.insert(
                "/sys/devices/system/cpu/cpufreq/policy4/cpuinfo_max_freq".into(),
                "2803200\n".into(),
            );
            files.insert(
                "/sys/devices/system/cpu/cpufreq/policy4/scaling_available_frequencies".into(),
                "825600 1689600 2150400 2227200 2803200\n".into(),
            );
            Self {
                mici: true,
                files,
                writes: Vec::new(),
                fail_writes: BTreeMap::new(),
                temps: temps.into_iter().collect(),
                fan_latches: true,
                kgsl_min: 1,
                kgsl_max: 1,
            }
        }
    }

    impl ClockSys for FakeSys {
        fn is_mici(&self) -> bool {
            self.mici
        }

        fn read(&self, path: &str) -> io::Result<String> {
            self.files
                .get(path)
                .cloned()
                .ok_or_else(|| io::Error::new(ErrorKind::NotFound, path))
        }

        fn write(&mut self, path: &str, value: &str) -> io::Result<()> {
            if let Some(queue) = self.fail_writes.get_mut(path) {
                if let Some(Some(kind)) = queue.pop_front() {
                    return Err(io::Error::new(kind, format!("injected failure on {path}")));
                }
            }
            // Enforce kernel kgsl invariant: min_pwrlevel <= max_pwrlevel on every write.
            if path == KGSL_MIN {
                let v: i32 = value.trim().parse().unwrap();
                assert!(v <= self.kgsl_max, "kgsl min {v} > max {}", self.kgsl_max);
                self.kgsl_min = v;
            } else if path == KGSL_MAX {
                let v: i32 = value.trim().parse().unwrap();
                assert!(self.kgsl_min <= v, "kgsl min {} > max {v}", self.kgsl_min);
                self.kgsl_max = v;
            }
            self.writes.push((path.to_owned(), value.to_owned()));
            if path == FAN_GPIO_DIR {
                match value {
                    "high" => {
                        if self.fan_latches {
                            self.files.insert(FAN_GPIO_DIR.into(), "out\n".into());
                            self.files.insert(FAN_GPIO_VAL.into(), "1\n".into());
                        }
                    }
                    "low" => {
                        self.files.insert(FAN_GPIO_DIR.into(), "out\n".into());
                        self.files.insert(FAN_GPIO_VAL.into(), "0\n".into());
                    }
                    "in" => {
                        self.files.insert(FAN_GPIO_DIR.into(), "in\n".into());
                        self.files.insert(FAN_GPIO_VAL.into(), "0\n".into());
                    }
                    _ => {}
                }
            } else {
                self.files.insert(path.to_owned(), format!("{value}\n"));
            }
            Ok(())
        }

        fn read_thermal_max_c(&mut self) -> Option<f32> {
            self.temps.pop_front().flatten()
        }
    }

    #[test]
    fn only_skip_confirmed_online_cores_and_performance_governors() {
        let mut sys = FakeSys::mici([]);
        prepare_big_cores_and_governors(&mut sys);
        assert_eq!(sys.writes.len(), 6);
        sys.writes.clear();
        prepare_big_cores_and_governors(&mut sys);
        assert!(sys.writes.is_empty());
        let cpu = "/sys/devices/system/cpu/cpu6/online";
        let gov = "/sys/devices/system/cpu/cpufreq/policy4/scaling_governor";
        sys.files.insert(cpu.into(), "0\n".into());
        sys.files.insert(gov.into(), "schedutil\n".into());
        prepare_big_cores_and_governors(&mut sys);
        assert_eq!(sys.writes.len(), 2);
        assert_eq!(sys.files[cpu].trim(), "1");
        assert_eq!(sys.files[gov].trim(), "performance");
    }

    #[test]
    fn monitor_follows_thermal_hysteresis_and_restores_saved_modes_and_fan_gpio() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("CpuClockMode"), "1").unwrap();
        fs::write(dir.path().join("GpuClockMode"), "0").unwrap();
        let mut sys = FakeSys::mici([
            Some(65.0),
            Some(75.0),
            Some(80.0),
            Some(76.0),
            Some(70.0),
            Some(66.0),
        ]);
        let mut ticks = 0;
        monitor(&mut sys, dir.path(), |timeout| {
            if timeout.is_zero() {
                return false;
            }
            ticks += 1;
            ticks >= 5
        });

        let p4_writes: Vec<&str> = sys
            .writes
            .iter()
            .filter(|(p, _)| p == "/sys/devices/system/cpu/cpufreq/policy4/scaling_max_freq")
            .map(|(_, v)| v.as_str())
            .collect();
        // 65 -> unlock (2803200), 75 -> unchanged, 80 -> cap (1689600), 76 -> unchanged,
        // 70 -> unlock (2803200), exit at 66 -> restore CpuClockMode=1 (2227200).
        assert_eq!(p4_writes, vec!["2803200", "1689600", "2803200", "2227200"]);

        let fan_writes: Vec<&str> = sys
            .writes
            .iter()
            .filter(|(p, _)| p == FAN_GPIO_DIR)
            .map(|(_, v)| v.as_str())
            .collect();
        assert_eq!(fan_writes, vec!["high", "in"]);
        assert_eq!(sys.read(FAN_GPIO_DIR).unwrap().trim(), "in");
    }

    #[test]
    fn monitor_stays_capped_when_fan_does_not_latch_or_sensors_unavailable() {
        let dir = tempfile::tempdir().unwrap();
        let mut sys = FakeSys::mici([Some(55.0), Some(55.0)]);
        sys.fan_latches = false;
        monitor(&mut sys, dir.path(), |t| !t.is_zero());
        let p4_writes: Vec<&str> = sys
            .writes
            .iter()
            .filter(|(p, _)| p == "/sys/devices/system/cpu/cpufreq/policy4/scaling_max_freq")
            .map(|(_, v)| v.as_str())
            .collect();
        assert_eq!(p4_writes, vec!["1689600", "1689600"]);

        // Missing sensor fails closed to capped even when fan latches.
        let mut sys_missing = FakeSys::mici([None, None]);
        monitor(&mut sys_missing, dir.path(), |t| !t.is_zero());
        let p4_missing: Vec<&str> = sys_missing
            .writes
            .iter()
            .filter(|(p, _)| p == "/sys/devices/system/cpu/cpufreq/policy4/scaling_max_freq")
            .map(|(_, v)| v.as_str())
            .collect();
        assert_eq!(p4_missing, vec!["1689600", "1689600"]);
    }

    #[test]
    fn transient_clock_write_failure_keeps_fan_active_and_retries_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        let mut sys = FakeSys::mici([Some(60.0), Some(60.0), Some(60.0)]);
        sys.fail_writes.insert(
            "/sys/devices/system/cpu/cpufreq/policy4/scaling_max_freq".into(),
            VecDeque::from([Some(ErrorKind::InvalidInput), None, None]),
        );
        let mut ticks = 0;
        monitor(&mut sys, dir.path(), |t| {
            if t.is_zero() {
                return false;
            }
            ticks += 1;
            ticks >= 2
        });
        let fan_writes: Vec<&str> = sys
            .writes
            .iter()
            .filter(|(p, _)| p == FAN_GPIO_DIR)
            .map(|(_, v)| v.as_str())
            .collect();
        // Fan turned on once and restored only on exit (not dropped on transient error).
        assert_eq!(fan_writes, vec!["high", "in"]);
        let p4_writes: Vec<&str> = sys
            .writes
            .iter()
            .filter(|(p, _)| p == "/sys/devices/system/cpu/cpufreq/policy4/scaling_max_freq")
            .map(|(_, v)| v.as_str())
            .collect();
        assert_eq!(p4_writes, vec!["2803200", "1689600"]);
    }

    #[test]
    fn non_mici_device_performs_no_writes() {
        let dir = tempfile::tempdir().unwrap();
        let mut sys = FakeSys::mici([Some(50.0)]);
        sys.mici = false;
        monitor(&mut sys, dir.path(), |_| false);
        assert!(sys.writes.is_empty());
    }

    #[test]
    fn exit_while_hot_restores_saved_modes_with_thermal_cap_enabled() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("CpuClockMode"), "2").unwrap();
        fs::write(dir.path().join("GpuClockMode"), "2").unwrap();
        let mut sys = FakeSys::mici([Some(82.0), Some(83.0)]);
        monitor(&mut sys, dir.path(), |t| !t.is_zero());
        let p4_writes: Vec<&str> = sys
            .writes
            .iter()
            .filter(|(p, _)| p == "/sys/devices/system/cpu/cpufreq/policy4/scaling_max_freq")
            .map(|(_, v)| v.as_str())
            .collect();
        assert_eq!(p4_writes, vec!["1689600", "1689600"]);
        assert_eq!(sys.kgsl_min, 1);
        assert_eq!(sys.kgsl_max, 1);
    }

    #[test]
    fn guard_starts_on_fake_mici_tree_and_restores_promptly_on_drop() {
        let dir = tempfile::tempdir().unwrap();
        let sys_root = dir.path().join("sysroot");
        let params_root = dir.path().join("data/params");
        let params_d = params_root.join("d");
        fs::create_dir_all(&params_d).unwrap();
        fs::write(params_d.join("CpuClockMode"), "1").unwrap();
        fs::write(params_d.join("GpuClockMode"), "0").unwrap();

        fs::create_dir_all(sys_root.join("sys/firmware/devicetree/base")).unwrap();
        fs::write(sys_root.join("AGNOS"), "20.8\n").unwrap();
        fs::write(
            sys_root.join("sys/firmware/devicetree/base/model"),
            b"comma mici\0",
        )
        .unwrap();

        let gpio = sys_root.join("sys/class/gpio/gpio49");
        fs::create_dir_all(&gpio).unwrap();
        fs::write(gpio.join("direction"), "out\n").unwrap();
        fs::write(gpio.join("value"), "1\n").unwrap();

        for core in 4..8 {
            let p = sys_root.join(format!("sys/devices/system/cpu/cpu{core}"));
            fs::create_dir_all(&p).unwrap();
            fs::write(p.join("online"), "0\n").unwrap();
        }
        for (pol, max) in [("0", "1766400"), ("4", "2803200")] {
            let p = sys_root.join(format!("sys/devices/system/cpu/cpufreq/policy{pol}"));
            fs::create_dir_all(&p).unwrap();
            fs::write(p.join("cpuinfo_max_freq"), format!("{max}\n")).unwrap();
            fs::write(
                p.join("scaling_available_frequencies"),
                "825600 1689600 2227200 2803200\n",
            )
            .unwrap();
            fs::write(p.join("scaling_max_freq"), "1689600\n").unwrap();
            fs::write(p.join("scaling_governor"), "ondemand\n").unwrap();
        }
        let kgsl = sys_root.join("sys/class/kgsl/kgsl-3d0/devfreq");
        fs::create_dir_all(&kgsl).unwrap();
        fs::write(sys_root.join("sys/class/kgsl/kgsl-3d0/min_pwrlevel"), "1\n").unwrap();
        fs::write(sys_root.join("sys/class/kgsl/kgsl-3d0/max_pwrlevel"), "1\n").unwrap();
        fs::write(kgsl.join("governor"), "performance\n").unwrap();

        for (i, name) in THERMAL_ZONE_NAMES.iter().enumerate() {
            let z = sys_root.join(format!("sys/devices/virtual/thermal/thermal_zone{i}"));
            fs::create_dir_all(&z).unwrap();
            fs::write(z.join("type"), format!("{name}\n")).unwrap();
            fs::write(z.join("temp"), "55000\n").unwrap();
        }

        let mut paths = Paths::default();
        paths.system = sys_root.clone();
        paths.data = dir.path().join("data");
        let mut probe_sys = LinuxClockSys::new(sys_root.clone());
        assert!(probe_sys.is_mici());
        assert_eq!(probe_sys.read_thermal_max_c(), Some(55.0));

        // On plain files (non-sysfs), writing "high" stores literal "high" rather than kernel "out",
        // so fan latching safely fails closed (stays capped at 1689600), brings cpu4..7 online,
        // and Drop wakes immediately without waiting for the 1s poll interval.
        let guard = BootClocksGuard::start(&paths);
        let cpu4 = sys_root.join("sys/devices/system/cpu/cpu4/online");
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if fs::read_to_string(&cpu4).unwrap().trim() == "1" {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(fs::read_to_string(&cpu4).unwrap().trim(), "1");
        let dropped_at = Instant::now();
        drop(guard);
        assert!(
            dropped_at.elapsed() < Duration::from_millis(500),
            "guard drop should wake immediately without waiting 1s"
        );
        let p4_max = sys_root.join("sys/devices/system/cpu/cpufreq/policy4/scaling_max_freq");
        assert_eq!(fs::read_to_string(&p4_max).unwrap().trim(), "2227200");
        assert_eq!(
            fs::read_to_string(gpio.join("direction")).unwrap().trim(),
            "high"
        );
    }
}
