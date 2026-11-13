//! Authenticated encryption with the application's keys.
//!
//! When you need to store a secret and read it back later, such as a user's token for another
//! service, encrypt it. [`encrypt_string`] and [`decrypt_string`] encrypt strings with the
//! application's `APP_KEY`, and [`encrypt`] and [`decrypt`] do the same for any serializable
//! value, as JSON. Decrypting tries the current key, then each key in `APP_PREVIOUS_KEYS`, so you
//! can rotate the key without losing data.
//!
//! ```no_run
//! # fn example(token: &str) -> laravel::Result<()> {
//! let encrypted = laravel::crypt::encrypt_string(token)?;
//!
//! assert_eq!(laravel::crypt::decrypt_string(&encrypted)?, token);
//! # Ok(()) }
//! ```
//!
//! An [`Encrypter`] does the work with explicit keys. It encrypts with AES, either in CBC mode
//! with an HMAC-SHA256 MAC or in GCM mode, into a base64-encoded JSON payload.
//!
//! ```
//! use laravel::crypt::{Cipher, Encrypter};
//!
//! let encrypter = Encrypter::new([7; 32], Cipher::Aes256Cbc)?;
//! let payload = encrypter.encrypt_string("secret")?;
//!
//! assert_eq!(encrypter.decrypt_string(&payload)?, "secret");
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
//!
//! See [Encryption](https://github.com/laravel/rust-framework/blob/main/docs/encryption.md).

#[cfg(feature = "database")]
mod encrypted;
pub(crate) mod hmac;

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
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::config::app::App;
use crate::context::Context;

#[doc(hidden)]
#[cfg(feature = "database")]
pub use self::encrypted::{__KeepCiphertext, __decrypt_json, __encrypt_json, __same_json};
#[cfg(feature = "database")]
pub use self::encrypted::{Encryptable, Encrypted};

/// Encrypt a string with the application's key, as [`Encrypter::encrypt_string`] does.
///
/// # Errors
///
/// Fails when the application has no valid key, or the operating system can't provide random
/// bytes.
///
/// # Panics
///
/// Panics outside of the application. See [`Context`].
#[track_caller]
pub fn encrypt_string(value: &str) -> crate::Result<String> {
    Ok(Context::expect("laravel::crypt::encrypt_string()")
        .encrypter()?
        .encrypt_string(value)?)
}

/// Decrypt a string encrypted with [`encrypt_string`], trying the current key, then each previous
/// key.
///
/// # Errors
///
/// Fails without a valid key, or when the payload can't be decrypted, as
/// [`Encrypter::decrypt_string`] describes.
///
/// # Panics
///
/// Panics outside of the application. See [`Context`].
#[track_caller]
pub fn decrypt_string(payload: &str) -> crate::Result<String> {
    Ok(Context::expect("laravel::crypt::decrypt_string()")
        .encrypter()?
        .decrypt_string(payload)?)
}

/// Encrypt a serializable value with the application's key, as JSON.
///
/// # Errors
///
/// Fails when the application has no valid key, the value can't be serialized, or the operating
/// system can't provide random bytes.
///
/// # Panics
///
/// Panics outside of the application. See [`Context`].
#[track_caller]
pub fn encrypt<T: Serialize>(value: T) -> crate::Result<String> {
    Ok(Context::expect("laravel::crypt::encrypt()")
        .encrypter()?
        .encrypt(value)?)
}

/// Decrypt a value encrypted with [`encrypt`], trying the current key, then each previous key.
///
/// # Errors
///
/// Fails without a valid key, or when the payload can't be decrypted into a `T`.
///
/// # Panics
///
/// Panics outside of the application. See [`Context`].
#[track_caller]
pub fn decrypt<T: DeserializeOwned>(payload: &str) -> crate::Result<T> {
    Ok(Context::expect("laravel::crypt::decrypt()")
        .encrypter()?
        .decrypt(payload)?)
}

/// The cipher an [`Encrypter`] uses, set by `APP_CIPHER`. The default is AES-256-CBC.
///
/// It parses from its [name](Self::name), ignoring case, and displays in upper case, such as
/// `AES-256-CBC`.
///
/// ```
/// use laravel::crypt::Cipher;
///
/// let cipher: Cipher = "AES-256-GCM".parse()?;
///
/// assert_eq!(cipher, Cipher::Aes256Gcm);
/// assert_eq!(cipher.key_size(), 32);
/// # Ok::<(), laravel::crypt::KeyError>(())
/// ```
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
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

    /// The key's bytes, decoded when the key is `base64:...`, once they're the cipher's key size.
    fn parse_key(self, key: &[u8]) -> Result<Vec<u8>, KeyError> {
        let key = match key.strip_prefix(b"base64:") {
            Some(encoded) => BASE64.decode(encoded).map_err(|_| KeyError::InvalidEncoding)?,
            None => key.to_vec(),
        };

        if key.len() != self.key_size() {
            return Err(KeyError::InvalidLength {
                cipher: self,
                length: key.len(),
            });
        }

        Ok(key)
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

/// Encrypts values with its current key, and decrypts them with the current key or a previous
/// one. Clones share the keys.
///
/// Its debug output shows the cipher, never the keys.
#[derive(Clone)]
pub struct Encrypter {
    /// The current key, then the previous keys.
    keys: Arc<[Vec<u8>]>,
    cipher: Cipher,
}

impl Encrypter {
    /// An encrypter with one key, in either of the forms `APP_KEY` takes: the raw key bytes, or
    /// `base64:` and the encoded key, as [`generate_key`](Self::generate_key) returns.
    ///
    /// ```
    /// use laravel::crypt::{Cipher, Encrypter};
    ///
    /// let key = Encrypter::generate_key(Cipher::Aes256Gcm);
    /// let encrypter = Encrypter::new(&key, Cipher::Aes256Gcm)?;
    /// # Ok::<(), laravel::crypt::KeyError>(())
    /// ```
    ///
    /// # Errors
    ///
    /// Fails when a `base64:` key isn't valid base64, or the key isn't the cipher's key size.
    pub fn new(key: impl AsRef<[u8]>, cipher: Cipher) -> Result<Self, KeyError> {
        Ok(Self {
            keys: Arc::from([cipher.parse_key(key.as_ref())?]),
            cipher,
        })
    }

    /// An encrypter for the application's key, cipher, and previous keys.
    ///
    /// # Errors
    ///
    /// Fails when there's no key, or the key or a previous key isn't valid for the cipher.
    pub fn from_config(app: &App) -> Result<Self, KeyError> {
        let cipher = app.cipher;
        let key = cipher.parse_key(app.key.as_deref().ok_or(KeyError::Missing)?.as_bytes());
        let previous = app.previous_keys.iter().enumerate().map(|(index, previous)| {
            cipher
                .parse_key(previous.as_bytes())
                .map_err(|_| KeyError::InvalidPreviousKey {
                    cipher,
                    position: index + 1,
                })
        });

        Ok(Self {
            keys: std::iter::once(key).chain(previous).collect::<Result<_, _>>()?,
            cipher,
        })
    }

    /// A new random key for the cipher, as `base64:...` for `APP_KEY`.
    ///
    /// # Panics
    ///
    /// Panics when the operating system can't provide random bytes.
    #[must_use]
    pub fn generate_key(cipher: Cipher) -> String {
        let mut key = vec![0; cipher.key_size()];
        getrandom::fill(&mut key).unwrap_or_else(|error| {
            panic!("couldn't generate an application key: the operating system couldn't provide random bytes ({error})")
        });

        format!("base64:{}", BASE64.encode(key))
    }

    /// The current key.
    #[must_use]
    pub fn key(&self) -> &[u8] {
        &self.keys[0]
    }

    /// The current key, then the previous keys.
    pub fn keys(&self) -> impl Iterator<Item = &[u8]> {
        self.keys.iter().map(Vec::as_slice)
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

    /// Decrypt a string encrypted with [`encrypt_string`](Self::encrypt_string), trying the
    /// current key, then each previous key.
    ///
    /// # Errors
    ///
    /// Fails when the payload is invalid, was tampered with, was encrypted with another key, or
    /// doesn't hold UTF-8 text.
    pub fn decrypt_string(&self, payload: &str) -> Result<String, DecryptError> {
        self.decrypt_string_with_key(payload).map(|(value, _)| value)
    }

    /// Decrypt a string like [`decrypt_string`](Self::decrypt_string), with the position of the key
    /// that decrypted it: 0 for the current key, then 1 for the first previous key, and so on.
    pub(crate) fn decrypt_string_with_key(&self, payload: &str) -> Result<(String, usize), DecryptError> {
        let (bytes, key) = self.decrypt_bytes(payload)?;

        Ok((String::from_utf8(bytes).map_err(|_| DecryptError::Failed)?, key))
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

    /// Decrypt a value encrypted with [`encrypt`](Self::encrypt), trying the current key, then
    /// each previous key.
    ///
    /// # Errors
    ///
    /// Fails like [`Encrypter::decrypt_string`], or when the value isn't a `T`.
    pub fn decrypt<T: DeserializeOwned>(&self, payload: &str) -> Result<T, DecryptError> {
        serde_json::from_slice(&self.decrypt_bytes(payload)?.0).map_err(|_| DecryptError::Failed)
    }

    fn encrypt_bytes(&self, plaintext: &[u8]) -> Result<String, EncryptError> {
        let iv = random_bytes(self.cipher.iv_size())?;

        let (ciphertext, tag) = match self.cipher {
            Cipher::Aes128Cbc => (cbc_encrypt::<Aes128>(self.key(), &iv, plaintext), Vec::new()),
            Cipher::Aes256Cbc => (cbc_encrypt::<Aes256>(self.key(), &iv, plaintext), Vec::new()),
            Cipher::Aes128Gcm => gcm_encrypt::<Aes128Gcm>(self.key(), &iv, plaintext),
            Cipher::Aes256Gcm => gcm_encrypt::<Aes256Gcm>(self.key(), &iv, plaintext),
        };

        let iv = BASE64.encode(iv);
        let value = BASE64.encode(ciphertext);

        let mac = if self.cipher.is_aead() {
            String::new()
        } else {
            hmac::sign(self.key(), [&iv, &value])
        };

        Ok(Payload {
            iv,
            value,
            mac,
            tag: BASE64.encode(tag),
        }
        .encode())
    }

    /// The plaintext, with the position of the key that decrypted it.
    fn decrypt_bytes(&self, payload: &str) -> Result<(Vec<u8>, usize), DecryptError> {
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

    fn cbc_decrypt<C>(
        &self,
        payload: &Payload,
        iv: &[u8],
        ciphertext: &[u8],
        tag: &[u8],
    ) -> Result<(Vec<u8>, usize), DecryptError>
    where
        C: BlockCipherDecrypt,
        cbc::Decryptor<C>: KeyIvInit + BlockModeDecrypt,
    {
        if !tag.is_empty() {
            return Err(DecryptError::Failed);
        }

        let (position, key) = self
            .keys()
            .enumerate()
            .find(|(_, key)| hmac::verify(key, [&payload.iv, &payload.value], &payload.mac))
            .ok_or(DecryptError::InvalidMac)?;

        let plaintext = cbc_decrypt::<C>(key, iv, ciphertext).ok_or(DecryptError::Failed)?;

        Ok((plaintext, position))
    }

    fn gcm_decrypt<C: KeyInit + AeadInOut>(
        &self,
        iv: &[u8],
        ciphertext: &[u8],
        tag: &[u8],
    ) -> Result<(Vec<u8>, usize), DecryptError> {
        if tag.len() != GCM_TAG_SIZE {
            return Err(DecryptError::Failed);
        }

        self.keys()
            .enumerate()
            .find_map(|(position, key)| Some((gcm_decrypt::<C>(key, iv, ciphertext, tag)?, position)))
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

/// The application's encrypter, which the kernel puts in each request's extensions.
pub(crate) fn of_request(extensions: &http::Extensions) -> Result<&Encrypter, KeyError> {
    extensions
        .get::<Result<Encrypter, KeyError>>()
        .ok_or(KeyError::Missing)?
        .as_ref()
        .map_err(Clone::clone)
}

#[derive(Serialize, Deserialize)]
struct Payload {
    iv: String,
    value: String,
    mac: String,
    #[serde(default)]
    tag: String,
}

impl Payload {
    fn encode(&self) -> String {
        let json = serde_json::to_vec(self).expect("a payload of strings serializes");

        BASE64.encode(json)
    }

    fn decode(payload: &str) -> Result<Self, DecryptError> {
        let json = BASE64
            .decode(payload.trim())
            .map_err(|_| DecryptError::InvalidPayload)?;

        serde_json::from_slice(&json).map_err(|_| DecryptError::InvalidPayload)
    }
}

fn random_bytes(length: usize) -> Result<Vec<u8>, EncryptError> {
    let mut bytes = vec![0; length];
    getrandom::fill(&mut bytes).map_err(EncryptError::Random)?;

    Ok(bytes)
}

fn cbc_encrypt<C>(key: &[u8], iv: &[u8], plaintext: &[u8]) -> Vec<u8>
where
    C: BlockCipherEncrypt,
    cbc::Encryptor<C>: KeyIvInit + BlockModeEncrypt,
{
    cbc::Encryptor::<C>::new_from_slices(key, iv)
        .expect("the key and IV fit the cipher")
        .encrypt_padded_vec::<Pkcs7>(plaintext)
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

fn gcm_encrypt<C: KeyInit + AeadInOut>(key: &[u8], iv: &[u8], plaintext: &[u8]) -> (Vec<u8>, Vec<u8>) {
    let cipher = C::new_from_slice(key).expect("the key fits the cipher");
    let nonce = Nonce::<C>::try_from(iv).expect("the IV fits the cipher");

    let mut buffer = plaintext.to_vec();
    let tag = cipher
        .encrypt_inout_detached(&nonce, b"", buffer.as_mut_slice().into())
        .expect("GCM encrypts up to 64 GiB");

    (buffer, tag.to_vec())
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
#[non_exhaustive]
pub enum KeyError {
    /// There's no `APP_KEY`.
    #[error("no application encryption key has been specified; run `cargo run -- key:generate` to create one")]
    Missing,
    /// The key isn't valid base64.
    #[error("the application encryption key isn't valid base64")]
    InvalidEncoding,
    /// The key isn't the cipher's key size.
    #[error(
        "the application encryption key is {length} bytes, but {cipher} needs {}; run `cargo run -- key:generate` to create a new one",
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
        "key {position} of `APP_PREVIOUS_KEYS` isn't a valid {cipher} key; list previous keys as they were set in `APP_KEY`, with their `base64:` prefix"
    )]
    InvalidPreviousKey {
        /// The cipher.
        cipher: Cipher,
        /// The key's position in the list, counting from 1.
        position: usize,
    },
    /// The cipher isn't supported.
    #[error(
        "the cipher `{0}` isn't supported; supported ciphers are: aes-128-cbc, aes-256-cbc, aes-128-gcm, aes-256-gcm"
    )]
    UnsupportedCipher(String),
}

/// A value couldn't be encrypted.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum EncryptError {
    /// The value couldn't be serialized as JSON.
    #[error("couldn't serialize the data for encryption")]
    Serialize(#[from] serde_json::Error),
    /// The operating system couldn't provide random bytes for the IV.
    #[error("couldn't encrypt the data: the operating system couldn't provide random bytes ({0})")]
    Random(getrandom::Error),
}

/// A payload couldn't be decrypted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum DecryptError {
    /// The payload isn't an encrypted payload.
    #[error("The payload is invalid.")]
    InvalidPayload,
    /// A CBC payload's MAC doesn't match any key, so it was tampered with or encrypted with another
    /// key.
    #[error("The MAC is invalid.")]
    InvalidMac,
    /// The ciphertext didn't decrypt, or the plaintext isn't the expected string or type. A GCM
    /// payload that was tampered with or encrypted with another key fails this way.
    #[error("Could not decrypt the data.")]
    Failed,
}

#[cfg(test)]
mod tests;
