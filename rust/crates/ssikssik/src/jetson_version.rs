//! Keep the USB update policy and web status in sync. The initial release
//! of a minor series is "0.9", subsequent fixes are "0.9.1", "0.9.2", etc.
pub const PATCH_BRIDGE: &str = "0.10.4-ssikssik-0.9";
pub const TARGET: &str = "0.10.4-ssikssik-0.9.1";
pub const BRIDGE: &str = "0.10.4-ssikssik-n16.5";

fn number(s: &str) -> Option<u32> {
    if !(1..=6).contains(&s.len()) || s.starts_with('0') || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

fn revision(version: &str) -> Option<(u32, u32)> {
    let value = version.strip_prefix("0.10.4-ssikssik-0.")?;
    match value.split_once('.') {
        Some((minor, patch)) => Some((number(minor)?, number(patch)?)),
        None => Some((number(value)?, 0)),
    }
}

pub fn known(version: &str) -> bool {
    revision(version).is_some()
        || version
            .strip_prefix("0.10.4-ssikssik-n16.")
            .and_then(number)
            .is_some()
}

pub fn next(version: &str) -> Option<&'static str> {
    next_for(version, TARGET)
}

// Older receivers trust only two-part versions in the original metadata fields.
fn next_for(version: &str, target: &'static str) -> Option<&'static str> {
    match version {
        "0.10.4-ssikssik-n16.4" => Some(BRIDGE),
        BRIDGE => Some(PATCH_BRIDGE),
        _ => {
            let current = revision(version)?;
            let bridge = revision(PATCH_BRIDGE)?;
            if ((5, 0)..bridge).contains(&current) {
                Some(PATCH_BRIDGE)
            } else {
                (bridge..revision(target)?)
                    .contains(&current)
                    .then_some(target)
            }
        }
    }
}

pub fn newer(version: &str) -> bool {
    revision(version) > revision(TARGET)
}

pub fn integrated_noo(version: &str) -> bool {
    // 0.9 implements the original graph and only accepts noo-v8-2.
    matches!(revision(version), Some((9, 1..)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patch_releases_sort_numerically_and_only_use_their_own_protocol() {
        const FIX: &str = "0.10.4-ssikssik-0.9.10";
        assert_eq!(next_for("0.10.4-ssikssik-0.8", FIX), Some(PATCH_BRIDGE));
        assert_eq!(next_for(BRIDGE, FIX), Some(PATCH_BRIDGE));
        assert_eq!(next_for(PATCH_BRIDGE, FIX), Some(FIX));
        assert_eq!(next_for("0.10.4-ssikssik-0.9.2", FIX), Some(FIX));
        assert_eq!(next_for("0.10.4-ssikssik-0.9.11", FIX), None);
        assert_eq!(next(PATCH_BRIDGE), Some(TARGET));
        assert_eq!(next(TARGET), None);
        assert!(!integrated_noo(PATCH_BRIDGE));
        assert!(integrated_noo("0.10.4-ssikssik-0.9.1"));
        assert!(!integrated_noo("0.10.4-ssikssik-0.8.1"));
        assert!(!integrated_noo("0.10.4-ssikssik-0.10"));
        for suffix in [
            "0.9.0",
            "0.9.",
            "0.9.-1",
            "0.9.01",
            "0.9.1.2",
            "0.9.1234567",
            "n16.5.1",
        ] {
            let version = format!("0.10.4-ssikssik-{suffix}");
            assert!(!known(&version));
            assert_eq!(next(&version), None);
            assert!(!integrated_noo(&version));
        }
    }
}
