//! Wi-Fi is a parked HELLO extension, never a frame, HUD or background update.
use super::{Client, Transport};
use crate::{
    wifi::{self, Stage},
    wire, Deadline, Error,
};
use serde_json::{json, Value};
use std::time::Duration;

impl<T: Transport> Client<T> {
    pub(super) fn wifi_eligible(&self, hello: &Value) -> bool {
        self.transport.gadget()
            && self.transport.version() == wire::Version::V3
            && hello["protocol"].as_u64() == Some(3)
            && hello["backend"] == "trt"
            && crate::physical::legacy_usb_peer(hello)
    }

    // No pick, host metadata, Wi-Fi result or provisioning packet in public status.
    fn wifi_hello(&mut self, request: Option<(&str, &wifi::Job)>) -> Result<Value, Error> {
        let nonce = self.client_nonce.as_deref().ok_or(Error::Closed)?;
        let mut body =
            json!({"client":{"name":"jetlinkd-rs","nonce":nonce,"ssikssik_n16":1,"ssik_n16":1}});
        if let Some((packet, _)) = request {
            if packet.len() > 1024 {
                return Err(Error::Contract("invalid provisioning data"));
            }
            body["client"]["name"] = json!("provision");
            body["client"]["ssikssik_wifi"] = json!(packet);
        } else {
            body["client"]["ssikssik_host_ip"] = json!(1);
            if self.session.as_ref().is_some_and(|s| s.orin_noo_v8()) {
                body["client"][crate::noo_v8::V3_CAPABILITY] = json!(crate::parallax::PARALLAX_SHA);
            }
        }
        let bytes = serde_json::to_vec(&body)?;
        self.require_setup()?;
        let seq = {
            let _permit = match request {
                Some((_, job)) => match job.authorize() {
                    Some(guard) => Some(guard),
                    None => return Ok(Value::Null),
                },
                None => None,
            };
            self.send(1, &bytes, Deadline::after(Duration::from_millis(500))?)?
        };
        self.provisioning = request.is_some();
        // Server Session.greet() clears `request = nil` on every HELLO_REQ, so
        // the next modeld session must send ENGINE_REQ again before inference.
        if let Some(app) = &mut self.app {
            app.released = true;
        }
        let timeout = if matches!(request, Some(("offer", _))) {
            4
        } else {
            1
        };
        let reply = self.expect_setup(2, seq, Deadline::after(Duration::from_secs(timeout))?)?;
        let hello: Value = serde_json::from_slice(&reply.payload)
            .map_err(|_| Error::Contract("invalid provisioning HELLO"))?;
        if !self.wifi_eligible(&hello) {
            return Err(Error::Contract("USB peer changed"));
        }
        if let Some(session) = &self.session {
            crate::selection::check_loaded(&session.spec, &hello)?;
        }
        if request.is_some() {
            self.observe_server_version(&hello);
            self.server_version_observed = true;
        }
        Ok(hello)
    }

    /// Parked `provision` HELLO to read `ssikssik_update_v1`, which
    /// Jetson 0.10.4-ssikssik-0.6 includes only for `name == "provision"`.
    pub(super) fn probe_server_version(&mut self) -> Result<(), Error> {
        self.read_provision_version()?;
        self.resume_owner()
    }

    pub(super) fn read_provision_version(&mut self) -> Result<Value, Error> {
        let nonce = self.client_nonce.as_deref().ok_or(Error::Closed)?;
        let body =
            json!({"client":{"name":"provision","nonce":nonce,"ssikssik_n16":1,"ssik_n16":1}});
        let bytes = serde_json::to_vec(&body)?;
        self.require_setup()?;
        let seq = self.send(1, &bytes, Deadline::after(Duration::from_millis(500))?)?;
        self.provisioning = true;
        if let Some(app) = &mut self.app {
            app.released = true;
        }
        let reply = self.expect_setup(2, seq, Deadline::after(Duration::from_secs(1))?)?;
        let hello: Value = serde_json::from_slice(&reply.payload)
            .map_err(|_| Error::Contract("invalid server version HELLO"))?;
        if !self.wifi_eligible(&hello) {
            return Err(Error::Contract("USB peer changed"));
        }
        if let Some(session) = &self.session {
            crate::selection::check_loaded(&session.spec, &hello)?;
        }
        self.observe_server_version(&hello);
        self.server_version_observed = true;
        self.update_after = 0;
        self.update_if_needed(&hello)?;
        Ok(hello)
    }

    pub(super) fn resume_owner(&mut self) -> Result<(), Error> {
        if self.provisioning {
            self.wifi_hello(None)?;
        }
        Ok(())
    }

    pub(super) fn poll_wifi(&mut self) -> Result<(), Error> {
        let Some(mut session) = self.wifi.take() else {
            return Ok(());
        };
        let mut failed = false;
        session.poll(
            |packet, job| {
                let hello = self.wifi_hello(Some((packet, job))).map_err(|_| {
                    failed = true;
                    Stage::Failed
                })?;
                if hello["ssikssik_wifi"].as_u64() != Some(1) {
                    return Err(Stage::Upgrade);
                }
                Ok(hello["ssikssik_wifi_result"].clone())
            },
            wifi::prepare,
        );
        let preparing = session.preparing();
        self.wifi = Some(session);
        // An incomplete transport exchange leaves the stream unusable. The
        // usual owner teardown handles it, without retaining a pending send.
        if failed {
            return Err(Error::Contract("USB provisioning exchange interrupted"));
        }
        if !preparing {
            self.resume_owner()?;
        }
        Ok(())
    }
}
