//! Keep the USB update policy and web status in sync. The initial release
//! of a minor series is "0.9". A patch may carry one lower-case suffix
//! (0.9.2 < 0.9.2a < 0.9.2b < 0.9.3) once the receiver understands it.
pub const PATCH_BRIDGE: &str = "0.10.4-ssikssik-0.9";
pub const LETTER_BRIDGE: &str = "0.10.4-ssikssik-0.9.2";
pub const TARGET: &str = "0.10.4-ssikssik-0.9.2a";
pub const BRIDGE: &str = "0.10.4-ssikssik-n16.5";

fn number(s: &str) -> Option<u32> {
    if !(1..=6).contains(&s.len()) || s.starts_with('0') || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

fn revision(version: &str) -> Option<(u32, u32, u8)> {
    let value = version.strip_prefix("0.10.4-ssikssik-0.")?;
    match value.split_once('.') {
        Some((minor, patch)) => {
            let (digits, letter) = match patch.as_bytes().last() {
                Some(&c) if c.is_ascii_lowercase() => (&patch[..patch.len() - 1], c),
                _ => (patch, 0),
            };
            Some((number(minor)?, number(digits)?, letter))
        }
        None => Some((number(value)?, 0, 0)),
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
            let wanted = revision(target)?;
            let letters = revision(LETTER_BRIDGE)?;
            if current < (5, 0, 0) || current >= wanted {
                None
            } else if current < bridge {
                Some(PATCH_BRIDGE)
            } else if wanted.2 != 0 && current < letters {
                // 0.9 and 0.9.1 accept only numeric patch versions.
                (letters < wanted).then_some(LETTER_BRIDGE)
            } else {
                Some(target)
            }
        }
    }
}

pub fn newer(version: &str) -> bool {
    revision(version) > revision(TARGET)
}

pub fn integrated_noo(version: &str) -> bool {
    // 0.9 implements the original graph and only accepts noo-v8-2.
    matches!(revision(version), Some((9, 1.., _)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letter_fixes_use_the_first_compatible_receiver() {
        const A: &str = "0.10.4-ssikssik-0.9.2a";
        const B: &str = "0.10.4-ssikssik-0.9.2b";
        const NEXT: &str = "0.10.4-ssikssik-0.9.3";
        assert_eq!(next_for("0.10.4-ssikssik-0.8", A), Some(PATCH_BRIDGE));
        assert_eq!(next_for(PATCH_BRIDGE, A), Some(LETTER_BRIDGE));
        assert_eq!(next_for("0.10.4-ssikssik-0.9.1", A), Some(LETTER_BRIDGE));
        assert_eq!(next_for(LETTER_BRIDGE, A), Some(A));
        assert_eq!(next_for(A, B), Some(B));
        assert_eq!(next_for(B, NEXT), Some(NEXT));
        assert_eq!(next_for(A, A), None);
        assert_eq!(next_for(B, A), None);
        assert_eq!(next_for(NEXT, A), None);
        assert!(known(A) && integrated_noo(A));
        assert_eq!(TARGET, A);
        assert!(!newer(A) && newer(B) && next(A).is_none());
    }

    #[test]
    fn patch_releases_sort_numerically_and_only_use_their_own_protocol() {
        const FIX: &str = "0.10.4-ssikssik-0.9.10";
        assert_eq!(next_for("0.10.4-ssikssik-0.8", FIX), Some(PATCH_BRIDGE));
        assert_eq!(next_for(BRIDGE, FIX), Some(PATCH_BRIDGE));
        assert_eq!(next_for(PATCH_BRIDGE, FIX), Some(FIX));
        assert_eq!(next_for("0.10.4-ssikssik-0.9.2", FIX), Some(FIX));
        assert_eq!(next_for("0.10.4-ssikssik-0.9.11", FIX), None);
        assert_eq!(next(PATCH_BRIDGE), Some(LETTER_BRIDGE));
        assert_eq!(next(LETTER_BRIDGE), Some(TARGET));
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
            "0.9a",
            "0.9.a",
            "0.9.0a",
            "0.9.01a",
            "0.9.2A",
            "0.9.2aa",
            "0.9.2a1",
            "0.9.2é",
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
