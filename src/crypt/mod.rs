//! Authenticated encryption with the application's keys.
//!
//! Values are encrypted with AES in CBC mode (authenticated with an
//! HMAC-SHA256 MAC) or GCM mode, into a base64-encoded JSON payload.
//!
//! ```
//! use laravel::crypt::{Cipher, Encrypter};
//!
//! let encrypter = Encrypter::new(&[7; 32], Cipher::Aes256Cbc)?;
//! let payload = encrypter.encrypt_string("secret")?;
//!
//! assert_eq!(encrypter.decrypt_string(&payload)?, "secret");
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```

use std::fmt;
use std::str::FromStr;
use std::sync::Arc;

use aes::cipher::block_padding::Pkcs7;
use aes::cipher::{BlockCipherDecrypt, BlockCipherEncrypt, BlockModeDecrypt, BlockModeEncrypt, KeyIvInit};
use aes::{Aes128, Aes256};
use aes_gcm::aead::{AeadInOut, KeyInit, Nonce, Tag};
use aes_gcm::{Aes128Gcm, Aes256Gcm};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use hmac::{Hmac, Mac};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use sha2::Sha256;

use crate::config::App;
use crate::context::Context;

/// Encrypt a string with the application's key.
///
/// # Errors
///
/// Fails when the application has no valid key.
///
/// # Panics
///
/// Panics outside of the application: see [`Context`](crate::context::Context).
#[track_caller]
pub fn encrypt_string(value: &str) -> crate::Result<String> {
    Ok(Context::expect("laravel::crypt::encrypt_string()")
        .encrypter()?
        .encrypt_string(value)?)
}

/// Decrypt a string with the application's keys.
///
/// # Errors
///
/// Fails without a valid key, or when the payload can't be decrypted.
///
/// # Panics
///
/// Panics outside of the application: see [`Context`](crate::context::Context).
#[track_caller]
pub fn decrypt_string(payload: &str) -> crate::Result<String> {
    Ok(Context::expect("laravel::crypt::decrypt_string()")
        .encrypter()?
        .decrypt_string(payload)?)
}

/// Encrypt a serializable value with the application's key.
///
/// # Errors
///
/// Fails when the application has no valid key.
///
/// # Panics
///
/// Panics outside of the application: see [`Context`](crate::context::Context).
#[track_caller]
pub fn encrypt<T: Serialize>(value: T) -> crate::Result<String> {
    Ok(Context::expect("laravel::crypt::encrypt()")
        .encrypter()?
        .encrypt(value)?)
}

/// Decrypt a value encrypted with [`encrypt`].
///
/// # Errors
///
/// Fails without a valid key, or when the payload can't be decrypted
/// into a `T`.
///
/// # Panics
///
/// Panics outside of the application: see [`Context`](crate::context::Context).
#[track_caller]
pub fn decrypt<T: DeserializeOwned>(payload: &str) -> crate::Result<T> {
    Ok(Context::expect("laravel::crypt::decrypt()")
        .encrypter()?
        .decrypt(payload)?)
}

/// An encryption cipher.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Cipher {
    /// AES-128 in CBC mode, with an HMAC-SHA256 MAC.
    Aes128Cbc,
    /// AES-256 in CBC mode, with an HMAC-SHA256 MAC.
    #[default]
    Aes256Cbc,
    /// AES-128 in GCM mode.
    Aes128Gcm,
    /// AES-256 in GCM mode.
    Aes256Gcm,
}

/// The size of a GCM authentication tag, in bytes.
const GCM_TAG_SIZE: usize = 16;

impl Cipher {
    /// The key size, in bytes.
    #[must_use]
    pub const fn key_size(self) -> usize {
        match self {
            Self::Aes128Cbc | Self::Aes128Gcm => 16,
            Self::Aes256Cbc | Self::Aes256Gcm => 32,
        }
    }

    /// The cipher's name, such as `aes-256-cbc`.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Aes128Cbc => "aes-128-cbc",
            Self::Aes256Cbc => "aes-256-cbc",
            Self::Aes128Gcm => "aes-128-gcm",
            Self::Aes256Gcm => "aes-256-gcm",
        }
    }

    const fn validate_key(self, key: &[u8]) -> Result<(), KeyError> {
        if key.len() != self.key_size() {
            return Err(KeyError::InvalidLength {
                cipher: self,
                length: key.len(),
            });
        }

        Ok(())
    }

    const fn iv_size(self) -> usize {
        if self.is_aead() { 12 } else { 16 }
    }

    const fn is_aead(self) -> bool {
        matches!(self, Self::Aes128Gcm | Self::Aes256Gcm)
    }
}

impl FromStr for Cipher {
    type Err = KeyError;

    fn from_str(name: &str) -> Result<Self, Self::Err> {
        [Self::Aes128Cbc, Self::Aes256Cbc, Self::Aes128Gcm, Self::Aes256Gcm]
            .into_iter()
            .find(|cipher| cipher.name().eq_ignore_ascii_case(name))
            .ok_or_else(|| KeyError::UnsupportedCipher(name.to_owned()))
    }
}

impl fmt::Display for Cipher {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.name().to_ascii_uppercase())
    }
}

/// Encrypts and decrypts values with the application key.
#[derive(Clone)]
pub struct Encrypter {
    key: Vec<u8>,
    previous_keys: Vec<Vec<u8>>,
    cipher: Cipher,
}

impl Encrypter {
    /// An encrypter with a raw key of the cipher's size.
    ///
    /// # Errors
    ///
    /// Fails when the key isn't the cipher's key size.
    pub fn new(key: &[u8], cipher: Cipher) -> Result<Self, KeyError> {
        cipher.validate_key(key)?;

        Ok(Self {
            key: key.to_vec(),
            previous_keys: Vec::new(),
            cipher,
        })
    }

    /// An encrypter for the application's key, cipher and previous keys.
    ///
    /// # Errors
    ///
    /// Fails when there's no key, or a key is invalid for the cipher.
    pub fn from_config(app: &App) -> Result<Self, KeyError> {
        let key = app.key.as_deref().ok_or(KeyError::Missing)?;
        let mut encrypter = Self::new(&parse_key(key)?, app.cipher)?;

        encrypter.previous_keys = app
            .previous_keys
            .iter()
            .enumerate()
            .map(|(index, previous)| {
                parse_key(previous)
                    .ok()
                    .filter(|previous| previous.len() == app.cipher.key_size())
                    .ok_or(KeyError::InvalidPreviousKey {
                        cipher: app.cipher,
                        position: index + 1,
                    })
            })
            .collect::<Result<_, _>>()?;

        Ok(encrypter)
    }

    /// A new random key for the cipher, as `base64:...` for `APP_KEY`.
    ///
    /// # Panics
    ///
    /// Panics when the operating system can't provide random bytes.
    #[must_use]
    pub fn generate_key(cipher: Cipher) -> String {
        let key = random_bytes(cipher.key_size()).unwrap_or_else(|error| panic!("{error}"));

        format!("base64:{}", BASE64.encode(key))
    }

    /// The current key.
    #[must_use]
    pub fn key(&self) -> &[u8] {
        &self.key
    }

    /// The current key, then the previous keys.
    pub fn keys(&self) -> impl Iterator<Item = &[u8]> {
        std::iter::once(self.key.as_slice()).chain(self.previous_keys.iter().map(Vec::as_slice))
    }

    /// The cipher.
    #[must_use]
    pub const fn cipher(&self) -> Cipher {
        self.cipher
    }

    /// Encrypt a string.
    ///
    /// # Errors
    ///
    /// Fails when the operating system can't provide random bytes.
    pub fn encrypt_string(&self, value: &str) -> Result<String, EncryptError> {
        self.encrypt_bytes(value.as_bytes())
    }

    /// Decrypt a string.
    ///
    /// # Errors
    ///
    /// Fails when the payload is invalid, was tampered with, or was
    /// encrypted with another key.
    pub fn decrypt_string(&self, payload: &str) -> Result<String, DecryptError> {
        String::from_utf8(self.decrypt_bytes(payload)?).map_err(|_| DecryptError::Failed)
    }

    /// Encrypt a serializable value, as JSON.
    ///
    /// Use [`encrypt_string`](Self::encrypt_string) for raw strings without JSON encoding.
    ///
    /// # Errors
    ///
    /// Fails when the value can't be serialized, or the operating system
    /// can't provide random bytes.
    pub fn encrypt<T: Serialize>(&self, value: T) -> Result<String, EncryptError> {
        let json = serde_json::to_vec(&value)?;

        self.encrypt_bytes(&json)
    }

    /// Decrypt a value encrypted with [`Encrypter::encrypt`].
    ///
    /// # Errors
    ///
    /// Fails like [`Encrypter::decrypt_string`], or when the value isn't a `T`.
    pub fn decrypt<T: DeserializeOwned>(&self, payload: &str) -> Result<T, DecryptError> {
        serde_json::from_slice(&self.decrypt_bytes(payload)?).map_err(|_| DecryptError::Failed)
    }

    fn encrypt_bytes(&self, plaintext: &[u8]) -> Result<String, EncryptError> {
        let iv = random_bytes(self.cipher.iv_size())?;

        let (ciphertext, tag) = match self.cipher {
            Cipher::Aes128Cbc => (cbc_encrypt::<Aes128>(&self.key, &iv, plaintext)?, Vec::new()),
            Cipher::Aes256Cbc => (cbc_encrypt::<Aes256>(&self.key, &iv, plaintext)?, Vec::new()),
            Cipher::Aes128Gcm => gcm_encrypt::<Aes128Gcm>(&self.key, &iv, plaintext)?,
            Cipher::Aes256Gcm => gcm_encrypt::<Aes256Gcm>(&self.key, &iv, plaintext)?,
        };

        let iv = BASE64.encode(iv);
        let value = BASE64.encode(ciphertext);

        // AEAD ciphers authenticate with their tag instead of a MAC...
        let mac = if self.cipher.is_aead() {
            String::new()
        } else {
            mac(&self.key, &iv, &value)?
        };

        Payload {
            iv,
            value,
            mac,
            tag: BASE64.encode(tag),
        }
        .encode()
    }

    fn decrypt_bytes(&self, payload: &str) -> Result<Vec<u8>, DecryptError> {
        let payload = Payload::decode(payload)?;

        let iv = BASE64.decode(&payload.iv).map_err(|_| DecryptError::InvalidPayload)?;
        let ciphertext = BASE64
            .decode(&payload.value)
            .map_err(|_| DecryptError::InvalidPayload)?;
        let tag = BASE64.decode(&payload.tag).map_err(|_| DecryptError::InvalidPayload)?;

        if iv.len() != self.cipher.iv_size() {
            return Err(DecryptError::InvalidPayload);
        }

        match self.cipher {
            Cipher::Aes128Cbc => self.cbc_decrypt::<Aes128>(&payload, &iv, &ciphertext, &tag),
            Cipher::Aes256Cbc => self.cbc_decrypt::<Aes256>(&payload, &iv, &ciphertext, &tag),
            Cipher::Aes128Gcm => self.gcm_decrypt::<Aes128Gcm>(&iv, &ciphertext, &tag),
            Cipher::Aes256Gcm => self.gcm_decrypt::<Aes256Gcm>(&iv, &ciphertext, &tag),
        }
    }

    /// Decrypt with the first key whose MAC matches.
    fn cbc_decrypt<C>(
        &self,
        payload: &Payload,
        iv: &[u8],
        ciphertext: &[u8],
        tag: &[u8],
    ) -> Result<Vec<u8>, DecryptError>
    where
        C: BlockCipherDecrypt,
        cbc::Decryptor<C>: KeyIvInit + BlockModeDecrypt,
    {
        if !tag.is_empty() {
            return Err(DecryptError::Failed);
        }

        let mac = hex::decode(&payload.mac).map_err(|_| DecryptError::InvalidMac)?;
        let key = self
            .keys()
            .find(|key| verify_mac(key, &payload.iv, &payload.value, &mac))
            .ok_or(DecryptError::InvalidMac)?;

        cbc_decrypt::<C>(key, iv, ciphertext).ok_or(DecryptError::Failed)
    }

    /// Decrypt with the first key whose tag matches.
    fn gcm_decrypt<C: KeyInit + AeadInOut>(
        &self,
        iv: &[u8],
        ciphertext: &[u8],
        tag: &[u8],
    ) -> Result<Vec<u8>, DecryptError> {
        if tag.len() != GCM_TAG_SIZE {
            return Err(DecryptError::Failed);
        }

        self.keys()
            .find_map(|key| gcm_decrypt::<C>(key, iv, ciphertext, tag))
            .ok_or(DecryptError::Failed)
    }
}

impl fmt::Debug for Encrypter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Encrypter")
            .field("cipher", &self.cipher)
            .finish_non_exhaustive()
    }
}

/// The application's encrypter, or why it has none, shared by the
/// application, the request context and requests.
#[derive(Debug, Clone)]
pub(crate) struct AppEncrypter(Arc<Result<Encrypter, KeyError>>);

impl AppEncrypter {
    pub(crate) fn new(encrypter: Result<Encrypter, KeyError>) -> Self {
        Self(Arc::new(encrypter))
    }

    /// The encrypter.
    ///
    /// # Errors
    ///
    /// Fails when the application has no valid key.
    pub(crate) fn get(&self) -> Result<&Encrypter, KeyError> {
        self.0.as_ref().as_ref().map_err(Clone::clone)
    }
}

/// The encrypted payload's JSON envelope.
#[derive(Serialize, Deserialize)]
struct Payload {
    iv: String,
    value: String,
    mac: String,
    #[serde(default)]
    tag: String,
}

impl Payload {
    fn encode(&self) -> Result<String, EncryptError> {
        let json = serde_json::to_vec(self)?;

        Ok(BASE64.encode(json))
    }

    fn decode(payload: &str) -> Result<Self, DecryptError> {
        let json = BASE64
            .decode(payload.trim())
            .map_err(|_| DecryptError::InvalidPayload)?;

        serde_json::from_slice(&json).map_err(|_| DecryptError::InvalidPayload)
    }
}

/// Decode an `APP_KEY`: `base64:...`, or the raw key.
fn parse_key(key: &str) -> Result<Vec<u8>, KeyError> {
    key.strip_prefix("base64:").map_or_else(
        || Ok(key.as_bytes().to_vec()),
        |encoded| BASE64.decode(encoded).map_err(|_| KeyError::InvalidEncoding),
    )
}

fn random_bytes(length: usize) -> Result<Vec<u8>, EncryptError> {
    let mut bytes = vec![0; length];
    getrandom::fill(&mut bytes).map_err(EncryptError::Random)?;

    Ok(bytes)
}

type HmacSha256 = Hmac<Sha256>;

/// The hex HMAC-SHA256 of the base64 IV and value.
fn mac(key: &[u8], iv: &str, value: &str) -> Result<String, EncryptError> {
    let mut mac = <HmacSha256 as hmac::KeyInit>::new_from_slice(key).map_err(|_| EncryptError::Failed)?;
    mac.update(iv.as_bytes());
    mac.update(value.as_bytes());

    Ok(hex::encode(mac.finalize().into_bytes()))
}

/// Verify a MAC in constant time.
fn verify_mac(key: &[u8], iv: &str, value: &str, expected: &[u8]) -> bool {
    let Ok(mut mac) = <HmacSha256 as hmac::KeyInit>::new_from_slice(key) else {
        return false;
    };

    mac.update(iv.as_bytes());
    mac.update(value.as_bytes());

    mac.verify_slice(expected).is_ok()
}

fn cbc_encrypt<C>(key: &[u8], iv: &[u8], plaintext: &[u8]) -> Result<Vec<u8>, EncryptError>
where
    C: BlockCipherEncrypt,
    cbc::Encryptor<C>: KeyIvInit + BlockModeEncrypt,
{
    let encryptor = cbc::Encryptor::<C>::new_from_slices(key, iv).map_err(|_| EncryptError::Failed)?;

    Ok(encryptor.encrypt_padded_vec::<Pkcs7>(plaintext))
}

fn cbc_decrypt<C>(key: &[u8], iv: &[u8], ciphertext: &[u8]) -> Option<Vec<u8>>
where
    C: BlockCipherDecrypt,
    cbc::Decryptor<C>: KeyIvInit + BlockModeDecrypt,
{
    cbc::Decryptor::<C>::new_from_slices(key, iv)
        .ok()?
        .decrypt_padded_vec::<Pkcs7>(ciphertext)
        .ok()
}

fn gcm_encrypt<C: KeyInit + AeadInOut>(
    key: &[u8],
    iv: &[u8],
    plaintext: &[u8],
) -> Result<(Vec<u8>, Vec<u8>), EncryptError> {
    let cipher = C::new_from_slice(key).map_err(|_| EncryptError::Failed)?;
    let nonce = Nonce::<C>::try_from(iv).map_err(|_| EncryptError::Failed)?;

    let mut buffer = plaintext.to_vec();
    let tag = cipher
        .encrypt_inout_detached(&nonce, b"", buffer.as_mut_slice().into())
        .map_err(|_| EncryptError::Failed)?;

    Ok((buffer, tag.to_vec()))
}

fn gcm_decrypt<C: KeyInit + AeadInOut>(key: &[u8], iv: &[u8], ciphertext: &[u8], tag: &[u8]) -> Option<Vec<u8>> {
    let cipher = C::new_from_slice(key).ok()?;
    let nonce = Nonce::<C>::try_from(iv).ok()?;
    let tag = Tag::<C>::try_from(tag).ok()?;

    let mut buffer = ciphertext.to_vec();
    cipher
        .decrypt_inout_detached(&nonce, b"", buffer.as_mut_slice().into(), &tag)
        .ok()?;

    Some(buffer)
}

/// The application key is missing or invalid.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum KeyError {
    /// There's no `APP_KEY`.
    #[error("No application encryption key has been specified. Run `cargo run -- key:generate` to create one.")]
    Missing,
    /// The key isn't valid base64.
    #[error("The application encryption key isn't valid base64.")]
    InvalidEncoding,
    /// The key isn't the cipher's key size.
    #[error(
        "The application encryption key is {length} bytes, but {cipher} needs {}. Run `cargo run -- key:generate` to create a new one.",
        .cipher.key_size()
    )]
    InvalidLength {
        /// The cipher.
        cipher: Cipher,
        /// The key's length, in bytes.
        length: usize,
    },
    /// A previous key isn't valid base64, or isn't the cipher's key size.
    #[error(
        "Key {position} of `APP_PREVIOUS_KEYS` isn't a valid {cipher} key. List previous keys as they were set in `APP_KEY`, with their `base64:` prefix."
    )]
    InvalidPreviousKey {
        /// The cipher.
        cipher: Cipher,
        /// The key's position in the list, counting from 1.
        position: usize,
    },
    /// The cipher isn't supported.
    #[error(
        "The cipher `{0}` isn't supported. Supported ciphers are: aes-128-cbc, aes-256-cbc, aes-128-gcm, aes-256-gcm."
    )]
    UnsupportedCipher(String),
}

/// A value couldn't be encrypted.
#[derive(Debug, thiserror::Error)]
pub enum EncryptError {
    /// The value couldn't be serialized as JSON.
    #[error("Could not encrypt the data: {0}")]
    Serialize(#[from] serde_json::Error),
    /// The operating system couldn't provide random bytes for the IV.
    #[error("Could not encrypt the data: the operating system couldn't provide random bytes ({0})")]
    Random(getrandom::Error),
    /// The cipher failed.
    #[error("Could not encrypt the data.")]
    Failed,
}

/// A payload couldn't be decrypted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum DecryptError {
    /// The payload isn't an encrypted payload.
    #[error("The payload is invalid.")]
    InvalidPayload,
    /// The payload was tampered with, or encrypted with another key.
    #[error("The MAC is invalid.")]
    InvalidMac,
    /// Decryption failed.
    #[error("Could not decrypt the data.")]
    Failed,
}

#[cfg(test)]
mod tests;
