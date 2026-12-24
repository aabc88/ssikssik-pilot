use super::config::Config;
use crate::Error;
use openpilot_params::Params;
use openpilot_web_upload::{post_tmux_to_nas, tmux_payload, Fields, Value};
use std::{
    fs,
    process::{Command, Stdio},
};
#[path = "upload_build.rs"]
mod build;
#[path = "upload_snapshot.rs"]
mod snapshot;

pub struct Upload<'a> {
    pub config: &'a Config,
    pub params: &'a Params,
}
impl Upload<'_> {
    pub fn capture(&self) -> bool {
        let result = (|| {
            let path = self.config.data_root.join("media/tmux.log");
            match fs::remove_file(&path) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
            let output = fs::File::create(&path)?;
            let status = Command::new("tmux")
                .args(["capture-pane", "-pq", "-S-1000"])
                .stdout(output)
                .stderr(Stdio::piped())
                .output()?
                .status;
            if !status.success() || fs::metadata(&path)?.len() == 0 {
                return Err(Error::Contract("tmux capture failed"));
            }
            // Evidence only: a report without it is still a report.
            let summary = build::summary(
                &self.config.data_root.join("openpilot-build"),
                std::time::SystemTime::now(),
            );
            if !summary.is_empty() {
                use std::io::Write;
                if let Ok(mut file) = fs::OpenOptions::new().append(true).open(&path) {
                    let _ = file.write_all(summary.as_bytes());
                }
            }
            let _ = snapshot::backup(&self.config.data_root);
            Ok::<_, Error>(())
        })();
        if let Err(e) = result {
            eprintln!("carrot_man TMUX creation error: {e}");
            false
        } else {
            true
        }
    }
    pub fn save_toggles(&self) {
        if let Err(e) = snapshot::toggles(self.params, &self.config.data_root) {
            eprintln!("carrot_man save_toggle_values: {e}");
        }
    }
    fn payload(&self, why: &str) -> Fields {
        let mut payload = tmux_payload(why, |key| {
            self.params
                .get(key)
                .ok()
                .flatten()
                .map(|b| snapshot::utf8_ignore(&b))
                .unwrap_or_default()
        });
        let ip = nix::ifaddrs::getifaddrs().ok().and_then(|mut interfaces| {
            interfaces.find_map(|i| {
                let ip = i.address.as_ref()?.as_sockaddr_in()?.ip();
                (i.interface_name == "wlan0" && snapshot::private_ip(ip)).then(|| ip.to_string())
            })
        });
        payload.insert("local_ip".into(), ip.map_or(Value::Null, Value::Text));
        payload
    }
    pub fn send_to_nas(&self, why: &str, settings: bool) -> bool {
        let payload = self.payload(why);
        if settings {
            self.save_toggles();
        }
        let tmux = self.config.data_root.join("media/tmux.log");
        let toggles = self.config.data_root.join("toggle_values.json");
        match post_tmux_to_nas(&payload, &tmux, settings.then_some(toggles.as_path())) {
            Ok(()) => true,
            Err(error) => {
                eprintln!("ssikssik_man NAS tmux upload failed: {error}");
                false
            }
        }
    }
}
