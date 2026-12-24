//! One-shot NetworkManager changes for the web server, which has no
//! `WifiManager` of its own. Every call waits for the real outcome.
//!
//! Secrets only travel over D-Bus: a command line would end up in procLog.
use crate::{bus, settings, Error};
use dbus::{
    arg::{AppendAll, PropMap, ReadAll, RefArg, Variant},
    blocking::{stdintf::org_freedesktop_dbus::Properties, Connection},
    Path,
};
use std::time::{Duration, Instant};

const WIRELESS: &str = "802-11-wireless";
const SECURITY: &str = "802-11-wireless-security";
const REPLY: Duration = Duration::from_secs(10);
const ACTIVATION: Duration = Duration::from_secs(45);
const ACTIVATED: u32 = 2;
const DEACTIVATED: u32 = 4;

pub struct Control {
    connection: Connection,
}

impl Control {
    pub fn open() -> Result<Self, Error> {
        Ok(Self {
            connection: Connection::new_system()?,
        })
    }

    fn call<A: AppendAll, R: ReadAll + 'static>(
        &self,
        path: &Path<'_>,
        interface: &str,
        method: &str,
        args: A,
    ) -> Result<R, Error> {
        self.connection
            .with_proxy(bus::NM, path, REPLY)
            .method_call(interface, method, args)
            .map_err(Error::Reply)
    }

    fn property<T: for<'b> dbus::arg::Get<'b> + 'static>(
        &self,
        path: &Path<'_>,
        interface: &str,
        name: &str,
    ) -> Result<T, Error> {
        self.connection
            .with_proxy(bus::NM, path, REPLY)
            .get(interface, name)
            .map_err(Error::Reply)
    }

    fn device(&self) -> Result<Path<'static>, Error> {
        let (path,) = self.call(
            &bus::NM_PATH.into(),
            bus::NM,
            "GetDeviceByIpIface",
            ("wlan0",),
        )?;
        Ok(path)
    }

    /// Saved Wi-Fi profiles for `ssid`, either access points or stations.
    fn profiles(&self, ssid: &str, access_point: bool) -> Result<Vec<Path<'static>>, Error> {
        let (paths,): (Vec<Path<'static>>,) = self.call(
            &bus::SETTINGS_PATH.into(),
            bus::SETTINGS,
            "ListConnections",
            (),
        )?;
        let mut found = Vec::new();
        for path in paths {
            // A profile can disappear between the two calls.
            let Ok((settings,)) =
                self.call::<_, (bus::Settings,)>(&path, bus::CONNECTION, "GetSettings", ())
            else {
                continue;
            };
            let Some(wifi) = settings.get(WIRELESS) else {
                continue;
            };
            let same = wifi
                .get("ssid")
                .and_then(|value| bus::bytes(value, "ssid").ok())
                .is_some_and(|bytes| bytes == ssid.as_bytes());
            let mode = wifi.get("mode").and_then(|value| value.0.as_str());
            if same && (mode == Some("ap")) == access_point {
                found.push(path);
            }
        }
        Ok(found)
    }

    fn hotspot(&self, ssid: &str) -> Result<Path<'static>, Error> {
        if let Some(path) = self.profiles(ssid, true)?.into_iter().next() {
            return Ok(path);
        }
        let (path,) = self.call(
            &bus::SETTINGS_PATH.into(),
            bus::SETTINGS,
            "AddConnection",
            (settings::hotspot(ssid),),
        )?;
        Ok(path)
    }

    /// The active connection on the Wi-Fi interface and its saved profile.
    fn active(&self, device: &Path<'_>) -> Result<Option<(Path<'static>, Path<'static>)>, Error> {
        let active: Path<'static> = self.property(device, bus::DEVICE, "ActiveConnection")?;
        if &*active == "/" {
            return Ok(None);
        }
        let profile = self.property(&active, bus::ACTIVE, "Connection")?;
        Ok(Some((active, profile)))
    }

    fn activate(&self, profile: &Path<'_>, device: &Path<'_>) -> Result<Path<'static>, Error> {
        let (active,) = self.call(
            &bus::NM_PATH.into(),
            bus::NM,
            "ActivateConnection",
            (profile, device, Path::from("/")),
        )?;
        Ok(active)
    }

    fn wait(&self, active: &Path<'_>) -> Result<(), Error> {
        let started = Instant::now();
        while started.elapsed() < ACTIVATION {
            // The object vanishes once NetworkManager gives up on it.
            match self.property::<u32>(active, bus::ACTIVE, "State") {
                Ok(ACTIVATED) => return Ok(()),
                Ok(DEACTIVATED) | Err(_) => return Err(Error::NotActivated),
                Ok(_) => std::thread::sleep(Duration::from_millis(250)),
            }
        }
        Err(Error::NotActivated)
    }

    /// Bring the previous network back so a failed change cannot leave the
    /// device unreachable.
    fn restore(&self, previous: Option<&Path<'_>>, device: &Path<'_>) {
        if let Some(profile) = previous {
            let restored = self
                .activate(profile, device)
                .and_then(|active| self.wait(&active));
            if let Err(error) = restored {
                eprintln!("Wi-Fi restore: {error}");
            }
        }
    }

    /// Whether wlan0 is an access point; an unreadable state counts as one.
    pub fn tethering_active(&self) -> bool {
        self.access_point().unwrap_or(true)
    }

    fn access_point(&self) -> Result<bool, Error> {
        let Some((_, profile)) = self.active(&self.device()?)? else {
            return Ok(false);
        };
        let (settings,): (bus::Settings,) =
            self.call(&profile, bus::CONNECTION, "GetSettings", ())?;
        let mode = settings
            .get(WIRELESS)
            .and_then(|wifi| wifi.get("mode"))
            .ok_or(Error::Property("mode"))?;
        Ok(mode.0.as_str() == Some("ap"))
    }

    pub fn set_tethering(&self, ssid: &str, enabled: bool) -> Result<(), Error> {
        let device = self.device()?;
        let hotspot = self.hotspot(ssid)?;
        let current = self.active(&device)?;
        if !enabled {
            let Some((active, _)) = current.filter(|(_, profile)| *profile == hotspot) else {
                return Ok(());
            };
            return self.call(
                &bus::NM_PATH.into(),
                bus::NM,
                "DeactivateConnection",
                (active,),
            );
        }
        let previous = current.map(|(_, profile)| profile);
        if previous.as_ref() == Some(&hotspot) {
            return Ok(());
        }
        let result = self
            .activate(&hotspot, &device)
            .and_then(|active| self.wait(&active));
        if result.is_err() {
            self.restore(previous.as_ref(), &device);
        }
        result
    }

    pub fn set_tethering_password(&self, ssid: &str, password: &str) -> Result<(), Error> {
        let hotspot = self.hotspot(ssid)?;
        let (settings,): (bus::Settings,) =
            self.call(&hotspot, bus::CONNECTION, "GetSettings", ())?;
        let (secrets,): (bus::Settings,) =
            self.call(&hotspot, bus::CONNECTION, "GetSecrets", (SECURITY,))?;
        let old = secrets
            .get(SECURITY)
            .and_then(|group| group.get("psk"))
            .and_then(|value| bus::text(value, "psk").ok());
        let device = self.device()?;
        let running = self
            .active(&device)?
            .is_some_and(|(_, profile)| profile == hotspot);
        self.save_password(&hotspot, settings, password)?;
        if !running {
            return Ok(());
        }
        let result = self
            .activate(&hotspot, &device)
            .and_then(|active| self.wait(&active));
        if result.is_err() {
            if let Some(old) = old {
                let (settings,): (bus::Settings,) =
                    self.call(&hotspot, bus::CONNECTION, "GetSettings", ())?;
                self.save_password(&hotspot, settings, &old)?;
            }
            self.restore(Some(&hotspot), &device);
        }
        result
    }

    fn save_password(
        &self,
        hotspot: &Path<'_>,
        mut settings: bus::Settings,
        password: &str,
    ) -> Result<(), Error> {
        settings
            .get_mut(SECURITY)
            .ok_or(Error::Property(SECURITY))?
            .insert("psk".into(), crate::settings::value(password.to_owned()));
        self.call(hotspot, bus::CONNECTION, "Update", (settings,))
    }

    pub fn connect_hidden(&self, ssid: &str, password: &str) -> Result<(), Error> {
        let device = self.device()?;
        let replaced = self.profiles(ssid, false)?;
        let previous = self.active(&device)?.map(|(_, profile)| profile);
        // Volatile until it works: a wrong password must not be saved.
        let options = PropMap::from([(
            "persist".to_owned(),
            Variant(Box::new("volatile".to_owned()) as Box<dyn RefArg>),
        )]);
        let (profile, active, _): (Path<'static>, Path<'static>, PropMap) = self.call(
            &bus::NM_PATH.into(),
            bus::NM,
            "AddAndActivateConnection2",
            (
                settings::connection(ssid, password, true),
                device.clone(),
                Path::from("/"),
                options,
            ),
        )?;
        let saved = self
            .wait(&active)
            .and_then(|()| self.call::<_, ()>(&profile, bus::CONNECTION, "Save", ()));
        if let Err(error) = saved {
            // Already gone when NetworkManager dropped the volatile profile.
            let _ = self.call::<_, ()>(&profile, bus::CONNECTION, "Delete", ());
            self.restore(previous.as_ref(), &device);
            return Err(error);
        }
        for old in replaced {
            if let Err(error) = self.call::<_, ()>(&old, bus::CONNECTION, "Delete", ()) {
                eprintln!("Wi-Fi old profile: {error}");
            }
        }
        Ok(())
    }
}
