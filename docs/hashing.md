# Hashing

- [Introduction](#introduction)
- [Configuration](#configuration)
- [Basic usage](#basic-usage)
    - [Hashing passwords](#hashing-passwords)
    - [Verifying that a password matches a hash](#verifying-that-a-password-matches-a-hash)
    - [Determining if a password needs to be rehashed](#determining-if-a-password-needs-to-be-rehashed)
- [Password length](#password-length)
- [Storing hashes](#storing-hashes)

<a name="introduction"></a>
## Introduction

The `laravel::hash` module hashes passwords with [bcrypt](https://en.wikipedia.org/wiki/Bcrypt), so you never store a user's password itself. Bcrypt is slow on purpose, and you can make it slower as hardware gets faster, so a stolen table of hashes is expensive to crack.

Hashes use bcrypt's standard `$2y$` format, which other bcrypt implementations read and write too, so a users table can move between applications.

<a name="configuration"></a>
## Configuration

Bcrypt's work factor, its rounds, comes from `BCRYPT_ROUNDS` and defaults to `12`. Each extra round doubles the time a hash takes:

```ini
BCRYPT_ROUNDS=12
```

Rounds must be between 4 and 31: any other value stops your application from starting. The section is `config.hashing`, so a config file can set it in code too:

```rust
config.hashing.rounds = 13;
```

Hashing is deliberately slow, so lower the rounds in your tests, for example to `4` with `.with_env(Env::from_iter([("BCRYPT_ROUNDS", "4")]))`.

<a name="basic-usage"></a>
## Basic usage

<a name="hashing-passwords"></a>
### Hashing passwords

To hash a password, call `make`. It returns a [`PasswordHash`](#storing-hashes) to store in your users table:

```rust
use laravel::hash;

pub async fn update_password(Valid(input): Valid<NewPassword>) -> laravel::Result<Redirect> {
    let password = hash::make(&input.password).await?;

    // Store the user's new password hash...

    Ok(Redirect::back())
}
```

Each call generates a new random salt, so hashing the same password twice gives two different hashes. Both verify.

`make` and `check` are async because bcrypt runs on Tokio's blocking pool: a hash takes a noticeable fraction of a second, and running it there leaves the task serving other requests free.

<a name="verifying-that-a-password-matches-a-hash"></a>
### Verifying that a password matches a hash

`check` verifies a plain-text password against a stored hash:

```rust
if hash::check("plain-text", &user.password).await {
    // The passwords match...
}
```

`check` returns `false`, rather than an error, for an empty hash, a malformed one, or one that bcrypt didn't make. Besides `$2y$`, it verifies the `$2a$` and `$2b$` hashes other bcrypt implementations produce.

<a name="determining-if-a-password-needs-to-be-rehashed"></a>
### Determining if a password needs to be rehashed

`needs_rehash` tells you whether a hash was made with different rounds from the ones you configure now, or isn't a `$2y$` hash. When it is, hash the password again after checking it, while you still have it, and store the new hash. That way, raising `BCRYPT_ROUNDS` upgrades your users' hashes as they log in:

```rust
if hash::check(&input.password, &user.password).await {
    if hash::needs_rehash(&user.password) {
        let password = hash::make(&input.password).await?;
        // Store the new hash...
    }

    // Log the user in...
}
```

<a name="password-length"></a>
## Password length

Bcrypt only uses the first 72 bytes of a password. Rather than silently ignoring the rest, which would let anyone who knows those 72 bytes log in, `make` refuses a longer password with a `PasswordTooLong` error, which responds with a `422`.

Limit your password fields' length in [validation](validation.md) so users see a friendly message instead:

```rust
#[derive(Deserialize, Validate)]
struct NewPassword {
    #[validate(required, min_length = 8, max_length = 72, confirmed)]
    password: String,
}
```

`max_length` counts characters, and a character can take up to 4 bytes, so a password made of many accented letters or emoji can pass validation and still be too long. To handle that case, match the error with `error.is::<hash::PasswordTooLong>()`. `hash::MAX_PASSWORD_BYTES` holds the limit.

`check` still compares the first 72 bytes of a longer password, so hashes that another application made from long passwords keep verifying.

<a name="storing-hashes"></a>
## Storing hashes

`PasswordHash` holds a stored hash. It works in [database queries](database.md) like a string: it binds as text, and `db::FromRow` structs and SQLx decode it from a text column. Unlike a `String`, it shows as `PasswordHash([redacted])` in debug output and doesn't implement `Serialize`, so a `User` struct holding one can't leak the hash into a JSON response or a log line:

```rust
use laravel::db;
use laravel::hash::PasswordHash;

#[derive(Debug, db::FromRow)]
pub struct User {
    pub id: i64,
    pub email: String,
    pub password: PasswordHash,
}
```

A struct that derives `Serialize` with a `PasswordHash` field doesn't compile. Serialize a separate type that leaves the hash out, or mark the field `#[serde(skip_serializing)]`.

To get the hash as text, use `as_str()` or `into_string()`. `PasswordHash::from(string)` wraps a hash you've read some other way.
