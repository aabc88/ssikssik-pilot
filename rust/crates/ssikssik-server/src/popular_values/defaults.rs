//! Original obfuscated defaults from server/services/popular_values.py; never emit decoded tokens.
pub(super) const DEFAULT_BASE_URL_KEY: u8 = 41;
pub(super) const DEFAULT_BASE_URL_BYTES: &[u8] = &[
    65, 93, 93, 89, 90, 19, 6, 6, 74, 89, 95, 7, 67, 70, 68, 64, 71, 66, 64, 26, 28, 29, 7, 69, 64,
    95, 76,
];
pub(super) const DEFAULT_CF_ACCESS_ID_KEY: u8 = 41;
pub(super) const DEFAULT_CF_ACCESS_ID_BYTES: &[u8] = &[];
pub(super) const DEFAULT_CF_ACCESS_SECRET_KEY: u8 = 41;
pub(super) const DEFAULT_CF_ACCESS_SECRET_BYTES: &[u8] = &[];

pub(super) fn decode(bytes: &[u8], key: u8) -> String {
    bytes.iter().map(|byte| char::from(byte ^ key)).collect()
}
