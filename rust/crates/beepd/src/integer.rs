#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum IntegerError {
    #[error("std::stoi invalid_argument (no decimal prefix)")]
    Invalid,
    #[error("std::stoi out_of_range (outside signed 32-bit range)")]
    Range,
}

/// The Cython get_int calls std::stoi directly, not Python int or Params.get.
pub fn integer(bytes: &[u8]) -> Result<i32, IntegerError> {
    if bytes.is_empty() {
        return Ok(0);
    }
    let mut input = bytes.iter().copied().peekable();
    while input
        .peek()
        .is_some_and(|byte| matches!(byte, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c))
    {
        input.next();
    }
    let negative = match input.peek() {
        Some(b'-') => {
            input.next();
            true
        }
        Some(b'+') => {
            input.next();
            false
        }
        _ => false,
    };
    let mut magnitude = 0_i64;
    let mut has_digits = false;
    while let Some(byte @ b'0'..=b'9') = input.next() {
        magnitude = magnitude * 10 + i64::from(byte - b'0');
        if magnitude > i64::from(i32::MAX) + i64::from(negative) {
            return Err(IntegerError::Range);
        }
        has_digits = true;
    }
    if !has_digits {
        return Err(IntegerError::Invalid);
    }
    i32::try_from(if negative { -magnitude } else { magnitude }).map_err(|_| IntegerError::Range)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_empty_whitespace_signs_and_prefix() {
        assert_eq!(integer(b""), Ok(0));
        assert_eq!(integer(b" \t\n\r\x0b\x0c42"), Ok(42));
        assert_eq!(integer(b"+17"), Ok(17));
        assert_eq!(integer(b"-007"), Ok(-7));
        assert_eq!(integer(b"15abc"), Ok(15));
        assert_eq!(integer(b"2147483647"), Ok(i32::MAX));
        assert_eq!(integer(b"-2147483648"), Ok(i32::MIN));
    }

    #[test]
    fn rejects_invalid_and_out_of_range_inputs() {
        for raw in [b"   ".as_slice(), b"+", b"-", b"abc", b"+-1"] {
            assert_eq!(integer(raw), Err(IntegerError::Invalid), "input={raw:?}");
        }
        for raw in [
            b"2147483648".as_slice(),
            b"-2147483649",
            b"99999999999999999999",
        ] {
            assert_eq!(integer(raw), Err(IntegerError::Range), "input={raw:?}");
        }
    }
}
