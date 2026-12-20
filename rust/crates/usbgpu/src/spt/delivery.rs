use super::*;
use crate::model_delivery::{self as delivery, assets, precompiled, Error as DeliveryError};
use std::{fs, io::Write, path::PathBuf};

impl Pin {
    pub fn binding(&self, root: &Path) -> Result<String, DeliveryError> {
        // Reuse the verified base package's firmware and camera warps only.
        let base = delivery::pinned_manifest();
        let package = assets::validate(root, &base.sha256, base.size)?;
        Ok(format!(
            "{:x}",
            Sha256::digest(format!(
                "SPTGPLN1:{}:{}",
                self.sha256, package.manifest_sha256
            ))
        ))
    }
    fn marker(&self, binding: &str) -> serde_json::Value {
        serde_json::json!({"serialization":"SPTGPLN1","model_sha256":self.sha256,
 "pickle":{"url":self.url,"size":self.size,"sha256":self.sha256},
 "runtime":{"sha256":binding},"catalog_url":self.url})
    }
    pub(crate) fn installed(
        &self,
        cache: &Path,
        assets: &Path,
    ) -> Result<Option<PathBuf>, DeliveryError> {
        let root = cache.join("precompiled").join(&self.sha256);
        let file = root.join("model.pkl");
        if root.join("rejected").exists() || !file.is_file() || file.metadata()?.len() != self.size
        {
            return Ok(None);
        }
        let marker = fs::read(root.join("installed.json"))
            .ok()
            .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok());
        Ok((marker == Some(self.marker(&self.binding(assets)?))).then_some(file))
    }
    pub(crate) fn install(
        &self,
        cache: &Path,
        assets: &Path,
    ) -> Result<Option<PathBuf>, DeliveryError> {
        let root = cache.join("precompiled").join(&self.sha256);
        let binding = self.binding(assets)?;
        let boot = delivery::failure::boot_identity();
        let rejected = root.join("rejected");
        if rejected.exists()
            && !(precompiled::consume_retry_request(&root, &self.sha256, &binding, &boot)
                || delivery::failure::retry_rejection(&root, &self.sha256, &boot))
        {
            return Ok(None);
        }
        let original = cache.join(self.manifest().cache_filename());
        if original.metadata()?.len() != self.size || delivery::sha256(&original)? != self.sha256 {
            return Err(DeliveryError::Invalid(
                "Chestnut plan checksum mismatch".into(),
            ));
        }
        fs::create_dir_all(&root)?;
        let file = root.join("model.pkl");
        let temp = tempfile::tempdir_in(&root)?;
        let staged = temp.path().join("model.pkl");
        if fs::hard_link(&original, &staged).is_err() {
            fs::copy(&original, &staged)?;
        }
        fs::rename(staged, &file)?;
        let mut marker = tempfile::NamedTempFile::new_in(&root)?;
        marker.write_all(&serde_json::to_vec(&self.marker(&binding))?)?;
        marker
            .persist(root.join("installed.json"))
            .map_err(|e| e.error)?;
        if rejected.exists() {
            let validation = root.join("boot_validation.json");
            if validation.exists() {
                fs::remove_file(validation)?;
            }
            fs::remove_file(rejected)?;
        }
        Ok(Some(file))
    }
}
