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

The `laravel::hash` module hashes passwords with [bcrypt](https://en.wikipedia.org/wiki/Bcrypt), so your database stores a hash instead of each user's password. Bcrypt is slow on purpose, which makes a stolen table of hashes expensive to crack. You can make it slower as hardware gets faster.

Laravel Omega writes hashes in bcrypt's standard `$2y$` format. Other bcrypt implementations read and write that format too, so one users table can serve several applications.

<a name="configuration"></a>
## Configuration

`BCRYPT_ROUNDS` sets bcrypt's cost, called its rounds. The default is `12`, and each extra round doubles the time a hash takes:

```ini
BCRYPT_ROUNDS=12
```

The rounds must be between 4 and 31. Any other value stops your application from starting. A config file can also set the rounds in code, through the `config.hashing` section:

```rust
config.hashing.rounds = 13;
```

At 12 rounds, one hash takes about 0.3 seconds of CPU time. At 4 rounds, it takes about a millisecond. Tests that use [`for_testing`](testing.md#configuring-your-tests), as the skeleton's do, hash with 4 rounds to stay fast.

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

Each call generates a new random salt, so two hashes of the same password differ. `check` accepts both.

`make` and `check` are async because they run bcrypt on Tokio's blocking pool. The runtime's worker threads keep serving other requests while a hash computes.

<a name="verifying-that-a-password-matches-a-hash"></a>
### Verifying that a password matches a hash

`check` verifies a plain-text password against a stored hash:

```rust
if hash::check("plain-text", &user.password).await {
    // The passwords match...
}
```

For an empty hash, a malformed hash, or a hash from another algorithm, `check` returns `false` instead of an error. Besides `$2y$` hashes, it verifies the `$2a$` and `$2b$` hashes that other bcrypt implementations produce.

<a name="determining-if-a-password-needs-to-be-rehashed"></a>
### Determining if a password needs to be rehashed

`needs_rehash` returns `true` when a hash uses different rounds from your configuration, or isn't a `$2y$` hash. In that case, hash the password again right after `check` accepts it, while you still have the plain-text password, and store the new hash. If you raise `BCRYPT_ROUNDS`, each user's hash then upgrades the next time they log in:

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

Bcrypt uses only the first 72 bytes of a password. If `make` ignored the rest, anyone who knew the first 72 bytes could log in. Instead, `make` refuses a longer password with a `PasswordTooLong` error, which responds with a `422`.

To show users a validation message instead of that error, declare the form's password field as a `Password`. In a struct that derives `Validate`, a `Password` field must be a string of at most 72 bytes, so a longer password fails validation with a message on the field:

```rust
use laravel::hash::Password;

#[derive(Deserialize, Validate)]
struct NewPassword {
    #[validate(required, min_length = 8, confirmed)]
    password: Password,
}
```

`Password` also keeps the plain-text password out of logs. Its debug output is `Password([redacted])`, and it doesn't implement `Serialize`. `make` and `check` take it directly. The limit is `hash::MAX_PASSWORD_BYTES`.

`check` accepts a longer password and compares its first 72 bytes. Hashes that another application made from long passwords still verify.

<a name="storing-hashes"></a>
## Storing hashes

`PasswordHash` holds a stored hash. [Database queries](database.md) bind it as text, and `db::FromRow` structs and SQLx decode it from a text column. Its debug output is `PasswordHash([redacted])`, and it doesn't implement `Serialize`. A `User` struct that holds one can't put the hash in a JSON response or a log line:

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

A struct that derives `Serialize` and has a `PasswordHash` field doesn't compile. Serialize a separate type that leaves out the hash, or mark the field `#[serde(skip_serializing)]`.

To read the hash as text, call `as_str()` or `into_string()`. To wrap a hash you read some other way, call `PasswordHash::from(string)`.
