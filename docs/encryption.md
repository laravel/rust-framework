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

Laravel Omega's encryption services give you a simple way to encrypt and decrypt text using AES-256 or AES-128. Every encrypted value is signed with a message authentication code (MAC), or uses authenticated GCM encryption, so it can't be read or modified without your key. A payload that has been tampered with simply fails to decrypt.

The same encrypter protects your [cookies](cookies.md), including cookie sessions, and your other [session](session.md) drivers when `SESSION_ENCRYPT=true`.

<a name="configuration"></a>
## Configuration

Before using Laravel Omega's encrypter, you must set the `APP_KEY` variable in your `.env` file. The `key:generate` command writes a cryptographically secure key for you:

```shell
cargo run -- key:generate
```

You may choose the cipher with `APP_CIPHER`. The default, `AES-256-CBC`, is a fine choice, and `AES-128-CBC`, `AES-128-GCM` and `AES-256-GCM` are available too.

Your application still starts with a missing or invalid key, so you can always run `key:generate` to fix it. Anything that needs encryption will fail until the key is valid. To replace a key that's already set, even an invalid one, pass `--force`:

```shell
cargo run -- key:generate --force
```

> [!WARNING]
> Data encrypted with the old key becomes unreadable unless you keep that key as a [previous key](#gracefully-rotating-encryption-keys).

<a name="gracefully-rotating-encryption-keys"></a>
### Gracefully Rotating Encryption Keys

If you change your application's key, every encrypted cookie, including the session cookie, becomes unreadable, which logs your users out. To avoid that, list your old keys in `APP_PREVIOUS_KEYS`, separated by commas:

```ini
APP_KEY="base64:J63qRTDLub5NuZvP+kb8YIorGS6qFYHKVo6u7179stY="
APP_PREVIOUS_KEYS="base64:2nLsGFGzyoae2ax3EF2Lyq/hH6QghBGLIq5uL+Gp8/w="
```

Laravel Omega always encrypts with the current key. When decrypting, it tries the current key first, then each previous key, so your users carry on uninterrupted. Keep a previous key for as long as you need to read data encrypted with it.

List each previous key exactly as it was set in `APP_KEY`, including its `base64:` prefix. As with an invalid `APP_KEY`, a previous key that isn't valid for the cipher makes encryption fail, with an error naming its position in the list.

<a name="using-the-encrypter"></a>
## Using the Encrypter

<a name="encrypting-a-value"></a>
### Encrypting a Value

You may encrypt a value using the `encrypt_string` function:

```rust
let payload = laravel::crypt::encrypt_string("my secret")?;
```

<a name="decrypting-a-value"></a>
### Decrypting a Value

You may decrypt a value using `decrypt_string`. If the value can't be decrypted, such as when its MAC is invalid, you'll get an error:

```rust
match laravel::crypt::decrypt_string(&payload) {
    Ok(secret) => { /* ... */ }
    Err(error) => { /* The payload was tampered with, or encrypted with another key... */ }
}
```

These functions find your application's key through the [context](context.md), so they work anywhere your application is running.

<a name="encrypting-other-types"></a>
### Encrypting Other Types

To encrypt something other than a string, use `encrypt` and `decrypt`. They work with any serializable type, stored as JSON:

```rust
let payload = laravel::crypt::encrypt(&settings)?;
let settings: Settings = laravel::crypt::decrypt(&payload)?;
```

<a name="an-encrypter-of-your-own"></a>
### An Encrypter of Your Own

To encrypt with a key other than your application's, create an `Encrypter` from the raw key bytes. AES-128 needs a 16-byte key, and AES-256 a 32-byte key:

```rust
use laravel::crypt::{Cipher, Encrypter};

let encrypter = Encrypter::new(&key, Cipher::Aes256Gcm)?;
let payload = encrypter.encrypt_string("my secret")?;
```

`Encrypter::generate_key(cipher)` generates a random key in the `base64:...` format `APP_KEY` uses. That string isn't raw bytes, so don't pass it to `new`. To build an encrypter from an encoded key and its cipher, use `Encrypter::from_config(&app_config)` with an `App` configuration section.

<a name="compatibility-with-laravel"></a>
## Compatibility With PHP Laravel

Laravel Omega's payloads match PHP Laravel's `Crypt`, and are tested against payloads from PHP Laravel's own encrypter. As long as both applications share a key, a string encrypted by one decrypts in the other.

Only strings are interchangeable, though. PHP Laravel serializes other values with PHP's `serialize`, while Laravel Omega uses JSON.
