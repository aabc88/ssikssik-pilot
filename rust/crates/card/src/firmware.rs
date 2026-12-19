mod codes;
mod custom;
mod matcher;
mod types;
pub use types::*;

pub fn platform_codes(
    brand: Brand,
    versions: &[Vec<u8>],
) -> std::collections::BTreeSet<(Vec<u8>, Option<Vec<u8>>)> {
    codes::extract(brand, versions.iter())
}

impl Catalog {
    pub fn load() -> Result<Self, serde_json::Error> {
        serde_json::from_str(include_str!("../data/firmware.json"))
    }

    pub fn selected_platform(&self, name: &str) -> Option<&str> {
        self.selected
            .iter()
            .find(|(choice, _)| choice == name)
            .map(|(_, platform)| platform.as_str())
    }

    pub fn match_car(
        &self,
        versions: &[Firmware],
        vin: &str,
        options: MatchOptions,
    ) -> Result<CarMatch, Error> {
        matcher::match_car(self, versions, vin, options)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn facelift_hybrid_is_a_manual_selection_only() {
        let catalog = super::Catalog::load().unwrap();
        assert_eq!(
            catalog.selected_platform("Kia K8 Hybrid PE (with HDA II) 2026"),
            Some("KIA_K8_HEV_PE")
        );
        assert_eq!(
            catalog.selected_platform("Kia K8 Hybrid (with HDA II) 2023"),
            Some("KIA_K8_HEV_1ST_GEN")
        );
        assert!(!catalog.models.iter().any(|m| m.name == "KIA_K8_HEV_PE"));
    }

    #[test]
    fn hyundai_requires_identification_evidence() {
        let mut catalog = Catalog::load().unwrap();
        catalog.models.retain(|m| m.name == "HYUNDAI_AZERA_7TH_GEN");
        assert_eq!(catalog.models.len(), 1);
        let mut dates = Live::new();
        for ecu in &catalog.models[0].firmware {
            let day = if ecu.ecu == Ecu::FwdRadar { 0x15 } else { 0x16 };
            dates
                .entry(ecu.target())
                .or_default()
                .insert(vec![0xf1, 0x8b, 0x20, 0x23, 0x11, day]);
        }
        assert!(matcher::exact(&catalog, &dates, Brand::Hyundai)
            .unwrap()
            .is_empty());
        catalog.models[0].firmware.clear();
        catalog.models[0].fuzzy_allowed = true;
        assert!(matcher::exact(&catalog, &Live::new(), Brand::Hyundai)
            .unwrap()
            .is_empty());
        assert!(custom::matches(&catalog, &Live::new(), "", Brand::Hyundai).is_empty());
    }

    #[test]
    fn genesis_gv80_pe_firmware_is_distinct_from_gv80_and_selectable() {
        let catalog = Catalog::load().unwrap();
        assert_eq!(
            catalog.selected_platform("Genesis GV80 PE (with HDA II) 2027"),
            Some("GENESIS_GV80_PE")
        );
        for name in ["GENESIS_GV80", "GENESIS_GV80_PE"] {
            let model = catalog
                .models
                .iter()
                .find(|m| m.name == name)
                .unwrap_or_else(|| panic!("missing firmware model {name}"));
            let mut live = Live::new();
            for ecu in &model.firmware {
                live.entry(ecu.target())
                    .or_default()
                    .extend(ecu.versions.iter().cloned());
            }
            let matched = matcher::exact(&catalog, &live, Brand::Hyundai).unwrap();
            assert_eq!(
                matched,
                std::collections::BTreeSet::from([name.to_owned()]),
                "{name}"
            );
        }
    }
}
