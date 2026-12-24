//! C numeric parsing: leading whitespace, then the longest numeric prefix.
//! `None` means no conversion or a range error, as `std::stof` and `std::stol` throw.
use nix::errno::Errno;

fn c_text(bytes: &[u8]) -> &[u8] {
    bytes.split(|&byte| byte == 0).next().unwrap_or_default()
}

/// `strtof` in the process locale, stopping at the first NUL.
#[expect(
    unsafe_code,
    reason = "exact C rounding, hex, inf/nan and ERANGE rules"
)]
pub fn strtof(bytes: &[u8]) -> Option<f32> {
    let mut text = c_text(bytes).to_vec();
    text.push(0);
    let mut end = std::ptr::null_mut();
    Errno::clear();
    // SAFETY: `text` is NUL-terminated and, with the writable end pointer,
    // outlives this synchronous call.
    let value = unsafe { libc::strtof(text.as_ptr().cast(), &mut end) };
    let range = Errno::last_raw() == libc::ERANGE;
    (end.cast_const() != text.as_ptr().cast() && !range).then_some(value)
}

/// The sign and digits a base-10 C conversion would consume.
fn decimal(bytes: &[u8]) -> (bool, &[u8]) {
    let space = |byte: &u8| matches!(byte, b' ' | b'\t'..=b'\r');
    let bytes = c_text(bytes);
    let start = bytes.iter().take_while(|byte| space(byte)).count();
    let bytes = &bytes[start..];
    let (negative, bytes) = match bytes.first() {
        Some(b'-') => (true, &bytes[1..]),
        Some(b'+') => (false, &bytes[1..]),
        _ => (false, bytes),
    };
    let length = bytes
        .iter()
        .take_while(|byte| byte.is_ascii_digit())
        .count();
    (negative, &bytes[..length])
}

fn accumulate(negative: bool, digits: &[u8]) -> Option<i64> {
    digits.iter().try_fold(0_i64, |value, digit| {
        let digit = i64::from(digit - b'0');
        value
            .checked_mul(10)?
            .checked_add(if negative { -digit } else { digit })
    })
}

/// Base-10 `strtol` with a 64-bit `long`.
pub fn strtol(bytes: &[u8]) -> Option<i64> {
    let (negative, digits) = decimal(bytes);
    if digits.is_empty() {
        return None;
    }
    accumulate(negative, digits)
}

/// `atoi` as glibc defines it: a saturating `strtol` truncated to `int`.
pub fn atoi(bytes: &[u8]) -> i32 {
    let (negative, digits) = decimal(bytes);
    accumulate(negative, digits).unwrap_or(if negative { i64::MIN } else { i64::MAX }) as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strtof_matches_stof() {
        for (text, expected) in [
            ("1.5", Some(1.5)),
            ("  2.25abc", Some(2.25)),
            ("-3", Some(-3.0)),
            ("0x10", Some(16.0)),
            ("1\x005", Some(1.0)),
            ("", None),
            ("abc", None),
            ("1e50", None),
            ("1e-60", None),
        ] {
            assert_eq!(strtof(text.as_bytes()), expected, "{text:?}");
        }
        assert_eq!(strtof(b"-inf"), Some(f32::NEG_INFINITY));
        assert!(strtof(b"nan").unwrap().is_nan());
        // A range error must not leak into the next conversion.
        assert_eq!(strtof(b"1e50"), None);
        assert_eq!(strtof(b"7"), Some(7.0));
    }

    #[test]
    #[expect(unsafe_code, reason = "compares with the C library")]
    fn integers_match_libc() {
        let mut inputs: Vec<Vec<u8>> = [
            "",
            " ",
            "0",
            "-0",
            "+7",
            "--7",
            "+-7",
            "+",
            "-",
            " \t\n\x0b\x0c\r42x",
            "42 1",
            "0x10",
            "1.9",
            "\x1c1",
            "a1",
            "1\x002",
            "2147483647",
            "2147483648",
            "-2147483648",
            "-2147483649",
            "4294967296",
            "9223372036854775807",
            "9223372036854775808",
            "-9223372036854775808",
            "-9223372036854775809",
            "99999999999999999999999",
            "-99999999999999999999999",
            "000000000000000000000000000012",
        ]
        .iter()
        .map(|text| text.as_bytes().to_vec())
        .collect();
        // Every short combination of the characters that steer the parser.
        let alphabet = b" \x0b+-019x\xff";
        for a in alphabet {
            for b in alphabet {
                for c in alphabet {
                    for d in alphabet {
                        inputs.push(vec![*a, *b, *c, *d]);
                    }
                }
            }
        }
        for input in inputs {
            let text = std::ffi::CString::new(c_text(&input)).unwrap();
            let mut end = std::ptr::null_mut();
            Errno::clear();
            // SAFETY: `text` is NUL-terminated and outlives both calls.
            let (long, int) = unsafe {
                let long = libc::strtol(text.as_ptr(), &mut end, 10);
                let range = Errno::last_raw() == libc::ERANGE;
                let none = end.cast_const() == text.as_ptr() || range;
                ((!none).then_some(long), libc::atoi(text.as_ptr()))
            };
            assert_eq!(strtol(&input), long, "strtol {input:?}");
            assert_eq!(atoi(&input), int, "atoi {input:?}");
        }
    }
}
