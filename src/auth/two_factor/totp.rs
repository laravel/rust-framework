//! Time-based one-time passwords, as RFC 6238 defines them, with the parameters every authenticator
//! app supports: HMAC-SHA1, six digits, and 30-second steps.

use hmac::{Hmac, KeyInit, Mac};
use sha1::Sha1;
use subtle::ConstantTimeEq;

/// The seconds each code lasts.
pub(super) const STEP_SECONDS: i64 = 30;

/// The digits in a code.
pub(super) const DIGITS: usize = 6;

/// The bytes in a secret: 160 bits, as RFC 4226 recommends.
pub(super) const SECRET_BYTES: usize = 20;

/// RFC 4648's Base32 alphabet, which authenticator apps read secrets in.
const BASE32: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";

/// The step that the Unix time `seconds` falls in.
pub(super) fn step_at(seconds: i64) -> i64 {
    seconds.div_euclid(STEP_SECONDS)
}

/// The code for `step`, with its leading zeros.
pub(super) fn code(secret: &[u8], step: i64) -> String {
    let mut mac = Hmac::<Sha1>::new_from_slice(secret).expect("HMAC accepts keys of any length");
    mac.update(&step.to_be_bytes());
    let hash = mac.finalize().into_bytes();

    // RFC 4226's dynamic truncation: the last nibble picks four bytes, without their top bit...
    let offset = usize::from(hash[hash.len() - 1] & 0x0f);
    let truncated =
        u32::from_be_bytes([hash[offset], hash[offset + 1], hash[offset + 2], hash[offset + 3]]) & 0x7fff_ffff;

    format!("{:0width$}", truncated % 1_000_000, width = DIGITS)
}

/// The steps around `now` whose code is `given`: the one before, the current one, and the one
/// after, for clocks that drift. Every step is compared in constant time.
pub(super) fn matching_steps(secret: &[u8], given: &str, now: i64) -> impl Iterator<Item = i64> {
    let current = step_at(now);
    let given = given.as_bytes().to_vec();

    [current - 1, current, current + 1]
        .into_iter()
        .filter(move |step| bool::from(code(secret, *step).as_bytes().ct_eq(&given)))
}

/// Whether `code` looks like a TOTP code, rather than a recovery code.
pub(super) fn is_code(code: &str) -> bool {
    code.len() == DIGITS && code.bytes().all(|byte| byte.is_ascii_digit())
}

/// `bytes` in Base32, without padding.
pub(super) fn base32(bytes: &[u8]) -> String {
    let mut encoded = String::with_capacity(bytes.len().div_ceil(5) * 8);
    let mut buffer = 0u16;
    let mut bits = 0;
    for &byte in bytes {
        buffer = (buffer << 8) | u16::from(byte);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            encoded.push(char::from(BASE32[usize::from((buffer >> bits) & 0x1f)]));
        }
    }
    if bits > 0 {
        encoded.push(char::from(BASE32[usize::from((buffer << (5 - bits)) & 0x1f)]));
    }

    encoded
}

/// The bytes that `encoded` holds in Base32, ignoring case and padding, or `None` for a character
/// outside the alphabet.
pub(super) fn from_base32(encoded: &str) -> Option<Vec<u8>> {
    let mut bytes = Vec::with_capacity(encoded.len() * 5 / 8);
    let mut buffer = 0u16;
    let mut bits = 0;
    for character in encoded.trim_end_matches('=').bytes() {
        let value = BASE32
            .iter()
            .position(|&letter| letter == character.to_ascii_uppercase())?;
        buffer = (buffer << 5) | u16::try_from(value).ok()?;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            bytes.push(u8::try_from((buffer >> bits) & 0xff).ok()?);
        }
    }

    Some(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// RFC 6238's SHA-1 secret, the ASCII digits `1234567890` twice.
    const SECRET: &[u8] = b"12345678901234567890";

    #[test]
    fn codes_match_rfc_6238s_test_vectors() {
        // The RFC lists eight digits; a six-digit code is the last six...
        for (seconds, expected) in [
            (59, "287082"),
            (1_111_111_109, "081804"),
            (1_111_111_111, "050471"),
            (1_234_567_890, "005924"),
            (2_000_000_000, "279037"),
            (20_000_000_000, "353130"),
        ] {
            assert_eq!(code(SECRET, step_at(seconds)), expected, "at {seconds}");
        }
    }

    #[test]
    fn a_code_works_from_the_step_before_until_the_step_after() {
        let given = code(SECRET, step_at(1_111_111_111));

        assert_eq!(
            matching_steps(SECRET, &given, 1_111_111_111).collect::<Vec<_>>(),
            [37_037_037]
        );
        assert_eq!(matching_steps(SECRET, &given, 1_111_111_111 - 30).count(), 1);
        assert_eq!(matching_steps(SECRET, &given, 1_111_111_111 + 30).count(), 1);
        assert_eq!(matching_steps(SECRET, &given, 1_111_111_111 + 60).count(), 0);
        assert_eq!(matching_steps(SECRET, "000000", 1_111_111_111).count(), 0);
    }

    #[test]
    fn base32_round_trips_and_matches_rfc_4648() {
        // RFC 4648, section 10, without padding...
        for (bytes, expected) in [
            ("", ""),
            ("f", "MY"),
            ("fo", "MZXQ"),
            ("foo", "MZXW6"),
            ("foob", "MZXW6YQ"),
            ("fooba", "MZXW6YTB"),
            ("foobar", "MZXW6YTBOI"),
        ] {
            assert_eq!(base32(bytes.as_bytes()), expected);
            assert_eq!(from_base32(expected).as_deref(), Some(bytes.as_bytes()));
        }

        assert_eq!(base32(SECRET), "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ");
        assert_eq!(from_base32("mzxw6ytboi======").as_deref(), Some(&b"foobar"[..]));
        assert_eq!(from_base32("MZXW1"), None);
    }

    #[test]
    fn only_six_digits_are_a_code() {
        assert!(is_code("012345"));
        assert!(!is_code("01234"));
        assert!(!is_code("0123456"));
        assert!(!is_code("a7k2m-9xq4p"));
        assert!(!is_code("01234a"));
    }
}
