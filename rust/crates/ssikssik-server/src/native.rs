/// C `printf("%f")` for a promoted float.
pub(crate) fn float_text(value: f32) -> String {
    let sign = if value.is_sign_negative() { "-" } else { "" };
    if value.is_nan() {
        return format!("{sign}nan");
    }
    // Both sides round the exact binary value half to even at six decimals.
    format!("{:.6}", f64::from(value))
}

#[cfg(test)]
mod tests {
    use super::float_text;

    #[test]
    #[expect(unsafe_code, reason = "compares with the C library")]
    fn matches_the_c_library() {
        let check = |value: f32| {
            let mut buffer = [0_u8; 64];
            // SAFETY: the buffer and its size are valid, and "%f" consumes one double.
            let length = unsafe {
                libc::snprintf(
                    buffer.as_mut_ptr().cast(),
                    buffer.len(),
                    c"%f".as_ptr(),
                    f64::from(value),
                )
            };
            let expected = std::str::from_utf8(&buffer[..length as usize]).unwrap();
            assert_eq!(float_text(value), expected, "{:#x}", value.to_bits());
        };
        for value in [
            0.0,
            -0.0,
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::MAX,
            f32::MIN,
            f32::MIN_POSITIVE,
            // Exact ties at the seventh decimal.
            0.007_812_5,
            0.023_437_5,
            -0.007_812_5,
            1.007_812_5,
        ] {
            check(value);
        }
        assert_eq!(float_text(f32::NAN.copysign(1.0)), "nan");
        assert_eq!(float_text(f32::NAN.copysign(-1.0)), "-nan");
        let mut bits = 1_u32;
        for _ in 0..200_000 {
            bits = bits.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let value = f32::from_bits(bits);
            if !value.is_nan() {
                check(value);
            }
        }
    }
}
