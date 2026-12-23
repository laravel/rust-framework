use std::fmt;

use hmac::{Hmac, KeyInit, Mac};
use serde::{Deserialize, Serialize};
use sha1::Sha1;
use subtle::ConstantTimeEq;

use crate::Result;
use crate::clock::system_timestamp;
use crate::time::Timestamp;

/// A user's authenticator secret, last accepted time step, and unused recovery codes.
/// Store this value in an encrypted column and omit it from serialized users.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TwoFactorCredentials {
    secret: [u8; 20],
    last_step: Option<i64>,
    recovery_codes: Vec<String>,
    enabled_at: Timestamp,
}

impl fmt::Debug for TwoFactorCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TwoFactorCredentials")
            .field("enabled_at", &self.enabled_at)
            .finish_non_exhaustive()
    }
}

#[doc(hidden)]
#[derive(Debug)]
pub enum Code {
    Authenticator,
    Recovery,
}

impl TwoFactorCredentials {
    /// Creates credentials for a test user. For a real user, start setup with `TwoFactor::enable`.
    ///
    /// ```
    /// let credentials = laravel::auth::TwoFactorCredentials::generate()?;
    /// assert_eq!(credentials.recovery_codes().len(), 8);
    /// assert_eq!(credentials.current_code().len(), 6);
    /// # Ok::<_, laravel::Error>(())
    /// ```
    ///
    /// # Errors
    ///
    /// Fails if the operating system can't supply random bytes.
    pub fn generate() -> Result<Self> {
        Ok(Self {
            secret: random()?,
            last_step: None,
            recovery_codes: recovery_codes()?,
            enabled_at: system_timestamp(),
        })
    }

    /// The recovery codes the user hasn't used yet.
    #[must_use]
    pub fn recovery_codes(&self) -> &[String] {
        &self.recovery_codes
    }

    /// When the user confirmed setup.
    #[must_use]
    pub fn enabled_at(&self) -> Timestamp {
        self.enabled_at
    }

    /// The six digits an authenticator app displays now, for use in tests.
    #[must_use]
    pub fn current_code(&self) -> String {
        code(&self.secret, step())
    }

    #[doc(hidden)]
    pub fn setup_key(&self) -> String {
        const ALPHABET: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
        let mut encoded = String::with_capacity(32);
        let mut buffer = 0u16;
        let mut bits = 0;
        for byte in self.secret {
            buffer = (buffer << 8) | u16::from(byte);
            bits += 8;
            while bits >= 5 {
                bits -= 5;
                encoded.push(char::from(ALPHABET[usize::from((buffer >> bits) & 31)]));
            }
        }
        encoded
    }

    #[doc(hidden)]
    pub fn confirm(&mut self, given: &str) -> bool {
        if !self.accept_totp(given) {
            return false;
        }
        self.enabled_at = system_timestamp();
        true
    }

    #[doc(hidden)]
    pub fn regenerate(&mut self) -> Result<()> {
        self.recovery_codes = recovery_codes()?;
        Ok(())
    }

    #[doc(hidden)]
    pub fn consume(&mut self, given: &str) -> Option<Code> {
        if self.accept_totp(given) {
            return Some(Code::Authenticator);
        }
        if given.len() != 11 {
            return None;
        }
        let given = given.to_ascii_lowercase();
        let index = self
            .recovery_codes
            .iter()
            .enumerate()
            .fold(None, |found, (i, candidate)| {
                found.or(bool::from(candidate.as_bytes().ct_eq(given.as_bytes())).then_some(i))
            })?;

        self.recovery_codes.remove(index);
        Some(Code::Recovery)
    }

    fn accept_totp(&mut self, given: &str) -> bool {
        if given.len() != 6 {
            return false;
        }
        let now = step();
        let matched = (now - 1..=now + 1)
            .filter(|&step| bool::from(code(&self.secret, step).as_bytes().ct_eq(given.as_bytes())))
            .max();
        if matched <= self.last_step {
            return false;
        }
        self.last_step = matched;
        true
    }
}

fn step() -> i64 {
    system_timestamp().as_second().div_euclid(30)
}

fn code(secret: &[u8; 20], step: i64) -> String {
    let mut mac = Hmac::<Sha1>::new_from_slice(secret).expect("HMAC accepts keys of any length");
    mac.update(&step.to_be_bytes());
    let hash = mac.finalize().into_bytes();

    // RFC 4226's dynamic truncation takes 31 bits at the offset in the last nibble...
    let offset = usize::from(hash[19] & 15);
    let value = u32::from_be_bytes([hash[offset], hash[offset + 1], hash[offset + 2], hash[offset + 3]]) & 0x7fff_ffff;
    format!("{:06}", value % 1_000_000)
}

fn recovery_codes() -> Result<Vec<String>> {
    const ALPHABET: &[u8; 32] = b"abcdefghijkmnpqrstuvwxyz23456789";
    (0..8)
        .map(|_| {
            let mut code: String = random::<10>()?
                .into_iter()
                .map(|byte| char::from(ALPHABET[usize::from(byte & 31)]))
                .collect();
            code.insert(5, '-');
            Ok(code)
        })
        .collect()
}

fn random<const N: usize>() -> Result<[u8; N]> {
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes).map_err(|error| crate::error::fail(format!("couldn't get random bytes: {error}")))?;
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    #[test]
    fn codes_match_the_last_six_digits_of_rfc_6238s_sha1_vectors() {
        for (seconds, expected) in [
            (59, "287082"),
            (1_111_111_109, "081804"),
            (1_234_567_890, "005924"),
            (20_000_000_000, "353130"),
        ] {
            assert_eq!(super::code(b"12345678901234567890", seconds / 30), expected);
        }
    }
}
