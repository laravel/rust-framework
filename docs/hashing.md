# Hashing

- [Introduction](#introduction)
- [Configuration](#configuration)
    - [Bcrypt](#bcrypt)
    - [Argon2id](#argon2id)
- [Basic usage](#basic-usage)
    - [Hashing passwords](#hashing-passwords)
    - [Storing hashes](#storing-hashes)
    - [Verifying that a password matches a hash](#verifying-that-a-password-matches-a-hash)
    - [Determining if a password needs to be rehashed](#determining-if-a-password-needs-to-be-rehashed)
    - [Migrating between algorithms](#migrating-between-algorithms)

<a name="introduction"></a>
## Introduction

The `laravel::hash` module hashes your users' passwords with bcrypt or Argon2id. Both algorithms let you tune how much work a hash takes and raise that cost as hardware gets faster. Slow is good when hashing passwords: the longer each guess takes, the longer an attacker needs to crack a stolen hash.

In most applications, you won't need to call this module directly. [Authentication](authentication.md) verifies and updates password hashes automatically, and [`create!` and `update!`](models.md#creating-models) hash plain passwords assigned to `PasswordHash` columns. Call `hash::make` directly when you need a hash outside a model write.

<a name="configuration"></a>
## Configuration

Select the hashing algorithm for new passwords with `HASH_DRIVER`. Laravel defaults to `bcrypt`, and supports `argon2id` as a first-class alternative:

```ini
HASH_DRIVER=bcrypt
```

To use Argon2id for new password hashes instead:

```ini
HASH_DRIVER=argon2id
```

You can also configure hashing in a config file via `laravel::config::hashing`:

```rust
use laravel::config::hashing::{Argon, Driver, Hashing};
use laravel::config::{self, Env};

#[config::section]
fn hashing(env: &Env) -> Hashing {
    Hashing {
        driver: Driver::Argon2id,
        argon: Argon {
            memory: 65_536,
            time: 4,
            threads: 1,
        },
        ..Hashing::from_env(env)
    }
}
```

Tests using [`for_testing`](testing.md#configuring-your-tests) automatically hash with low-cost defaults (`BCRYPT_ROUNDS=4`, `ARGON_MEMORY=64`, `ARGON_TIME=1`, `ARGON_THREADS=1`) to stay fast.

<a name="bcrypt"></a>
### Bcrypt

By default, bcrypt hashes passwords with a cost factor of `12`. You can adjust the work factor with `BCRYPT_ROUNDS` (between `4` and `31`), where each increment doubles the hashing time:

```ini
BCRYPT_ROUNDS=12
```

<a name="argon2id"></a>
### Argon2id

Argon2id is a memory-hard algorithm recommended by OWASP for password storage. By default, Laravel uses `65536` KiB of memory (64 MiB), `4` iterations, and `1` thread of parallelism—matching Laravel Classic's `config/hashing.php` defaults so Rust and PHP applications sharing a database agree without rehashing on every login. You can tune each parameter through the environment:

```ini
HASH_DRIVER=argon2id
ARGON_MEMORY=65536
ARGON_TIME=4
ARGON_THREADS=1
```

Memory is specified in KiB and must be at least `8 * ARGON_THREADS`. Invalid values stop the application from starting.

<a name="basic-usage"></a>
## Basic usage

<a name="hashing-passwords"></a>
### Hashing passwords

You may hash a password by calling `make`. It returns a [`PasswordHash`](#storing-hashes) to store in your users table. This sign-up handler hashes the password from its form and creates the user:

```rust
use laravel::hash::{self, Password};
use laravel::model::create;
use laravel::prelude::*;

#[laravel::input]
#[validate(anyone)]
pub struct SignUp {
    #[validate(required, max_length(255))]
    name: String,
    #[validate(required, email)]
    email: String,
    #[validate(required, password, confirmed)]
    password: Password,
}

pub async fn sign_up(Valid(form): Valid<SignUp>) -> laravel::Result<Redirect> {
    let password = hash::make(&form.password).await?;

    create!(User { name: &form.name, email: &form.email, password }).await?;

    Ok(Redirect::to("/login"))
}
```

Because `create!` and `update!` hash plain-text passwords automatically when assigning to a `PasswordHash` column, the handler above could skip `hash::make` and pass `password: &form.password` directly. Call `hash::make` yourself when you need the hash outside a model operation.

<a name="password-fields"></a>
#### Password fields

Declare password fields in your forms as `Password` rather than `String`. Its debug output is `Password([redacted])`, so the plain-text password stays out of your logs.

When using `bcrypt`, `Password` also enforces bcrypt's 72-byte limit. Bcrypt uses only the first 72 bytes of a password, so `make` rejects longer inputs with a `422` error, and a `Password` field fails validation with an error message on that field for display to the user. When `HASH_DRIVER=argon2id`, passwords are not limited to 72 bytes, so long passphrases are accepted without truncation.

<a name="storing-hashes"></a>
### Storing hashes

Store a hash in a `PasswordHash` field. [Database queries](database.md) bind and read it as text, and its debug output is `PasswordHash([redacted])`:

```rust
use laravel::hash::PasswordHash;
use laravel::model::model;

#[model]
pub struct User {
    pub id: i64,
    pub name: String,
    pub email: String,
    #[serde(skip)]
    pub password: PasswordHash,
}
```

`PasswordHash` doesn't implement `Serialize`, so a JSON response can't include the hash by accident. A struct that derives `Serialize` must mark the field `#[serde(skip)]`, or it doesn't compile.

<a name="verifying-that-a-password-matches-a-hash"></a>
### Verifying that a password matches a hash

The `hash::check` function verifies that a given plain-text password matches a stored hash, returning `false` if the password does not match or the hash is malformed. `hash::check` inspects the hash format (`$2y$`/`$2b$`/`$2a$` for bcrypt, `$argon2id$` for Argon2id) and verifies both algorithms regardless of which `HASH_DRIVER` is currently configured:

```rust
use laravel::hash;

if hash::check(&form.password, &user.password).await {
    // The passwords match...
}
```

To log a user in, use [`Auth::attempt`](authentication.md#attempting-a-login) instead. It checks the password for you, and takes as long to fail whether or not the account exists.

<a name="determining-if-a-password-needs-to-be-rehashed"></a>
### Determining if a password needs to be rehashed

`needs_rehash` returns `true` when a stored hash uses a different algorithm or different cost parameters than your current configuration. Rehash the password right after `check` succeeds while you still have the plain text:

```rust
use laravel::hash;

if hash::check(&form.password, &user.password).await {
    if hash::needs_rehash(&user.password) {
        let password = hash::make(&form.password).await?;
        // Store the new hash...
    }

    // Log the user in...
}
```

`Auth::attempt` does this for you, so after you raise `BCRYPT_ROUNDS`, tune Argon2id parameters, or switch `HASH_DRIVER`, each user's hash upgrades the next time they log in. A new hash also logs the user out of their [other devices](authentication.md#changing-a-password), so upgrading hashes logs each user out of their other devices once.

<a name="migrating-between-algorithms"></a>
### Migrating between algorithms

Because `hash::check` verifies both bcrypt and Argon2id hashes while `hash::needs_rehash` compares against your active `HASH_DRIVER`, you can migrate an existing application from bcrypt to Argon2id with zero downtime:

1. Set `HASH_DRIVER=argon2id` (and optionally tune `ARGON_MEMORY`, `ARGON_TIME`, and `ARGON_THREADS`).
2. Existing users continue logging in seamlessly against their stored bcrypt hashes.
3. On each successful `Auth::attempt`, Laravel automatically rehashes the password with Argon2id and saves the upgraded hash.
