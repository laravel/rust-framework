# Encryption

- [Introduction](#introduction)
- [Configuration](#configuration)
    - [Gracefully Rotating Encryption Keys](#gracefully-rotating-encryption-keys)
- [Using the Encrypter](#using-the-encrypter)
    - [Encrypting a Value](#encrypting-a-value)
    - [Decrypting a Value](#decrypting-a-value)
    - [Encrypting Other Types](#encrypting-other-types)
    - [An Encrypter of Your Own](#an-encrypter-of-your-own)
- [Compatibility With PHP Laravel](#compatibility-with-laravel)

<a name="introduction"></a>
## Introduction

The encrypter protects text with AES-256 or AES-128. CBC payloads include a message authentication code (MAC), while GCM uses authenticated encryption. Decryption rejects a payload whose authentication check fails.

The same encrypter protects [cookies](cookies.md), including cookie sessions. Other [session](session.md) drivers use it when `SESSION_ENCRYPT=true`.

<a name="configuration"></a>
## Configuration

Before using Laravel Omega's encrypter, you must set the `APP_KEY` variable in your `.env` file. Generate one with the `key:generate` command, which writes a cryptographically secure key for you:

```shell
cargo run -- key:generate
```

The cipher is chosen with `APP_CIPHER`. The default, `AES-256-CBC`, is a fine choice; `AES-128-CBC`, `AES-128-GCM` and `AES-256-GCM` are available too.

An application with a missing or invalid key still starts, so you can run `key:generate` to create or repair it. Anything that needs encryption fails until a valid key is configured. To replace an existing non-empty key, including an invalid one, run `cargo run -- key:generate --force`. Replacing a key makes data encrypted with the old key unreadable unless you retain it as a previous key.

<a name="gracefully-rotating-encryption-keys"></a>
### Gracefully Rotating Encryption Keys

Changing `APP_KEY` without retaining the old key makes existing encrypted cookies and other data unreadable. To keep them readable during rotation, list the old keys in `APP_PREVIOUS_KEYS`, separated by commas:

```ini
APP_KEY="base64:J63qRTDLub5NuZvP+kb8YIorGS6qFYHKVo6u7179stY="
APP_PREVIOUS_KEYS="base64:2nLsGFGzyoae2ax3EF2Lyq/hH6QghBGLIq5uL+Gp8/w="
```

Laravel Omega always encrypts with the current key. When decrypting, it tries the current key first, then the previous keys, so existing data remains readable while new values use the new key. Retain previous keys for as long as you need to read data encrypted with them.

List each previous key as it was set in `APP_KEY`, with its `base64:` prefix. Like an invalid `APP_KEY`, a previous key that isn't valid for the cipher fails anything that needs encryption, with an error naming its position in the list.

<a name="using-the-encrypter"></a>
## Using the Encrypter

<a name="encrypting-a-value"></a>
### Encrypting a Value

You may encrypt a value using `encrypt_string`. Every encrypted value is signed or authenticated, so it can't be tampered with:

```rust
let payload = laravel::crypt::encrypt_string("my secret")?;
```

<a name="decrypting-a-value"></a>
### Decrypting a Value

You may decrypt values using `decrypt_string`. If the value can not be properly decrypted, such as when the MAC is invalid, an error is returned:

```rust
match laravel::crypt::decrypt_string(&payload) {
    Ok(secret) => { /* ... */ }
    Err(error) => { /* The payload was tampered with, or encrypted with another key... */ }
}
```

These helpers use your application's key, through the [context](context.md), so they work anywhere your application is running.

<a name="encrypting-other-types"></a>
### Encrypting Other Types

`encrypt` and `decrypt` handle any serializable type, as JSON:

```rust
let payload = laravel::crypt::encrypt(&settings)?;
let settings: Settings = laravel::crypt::decrypt(&payload)?;
```

Pass a reference to keep using the original value, or pass the value directly when you no longer need it: `laravel::crypt::encrypt(settings)?`.

<a name="an-encrypter-of-your-own"></a>
### An Encrypter of Your Own

To encrypt with a key other than your application's, create an `Encrypter` from raw key bytes: 16 bytes for AES-128, or 32 for AES-256:

```rust
use laravel::crypt::{Cipher, Encrypter};

let encrypter = Encrypter::new(&key, Cipher::Aes256Gcm)?;
let payload = encrypter.encrypt_string("my secret")?;
```

`Encrypter::generate_key(cipher)` generates a random key in the `base64:...` format that `APP_KEY` expects. That encoded string isn't a raw byte key for `new`; use `Encrypter::from_config(&app_config)` to read an encoded key and its cipher from an `App` configuration.

<a name="compatibility-with-laravel"></a>
## Compatibility With PHP Laravel

Laravel Omega produces exactly the same encrypted payloads as PHP Laravel's `Crypt`, and this is tested against payloads from PHP Laravel's own encrypter. A string encrypted by Laravel Omega decrypts in PHP Laravel, and vice versa, as long as both use the same key.

PHP Laravel serializes values other than strings with PHP's `serialize`, while Laravel Omega uses JSON, so only strings are interchangeable between the two.
