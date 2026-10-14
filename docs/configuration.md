# Configuration

- [Introduction](#introduction)
- [Environment Configuration](#environment-configuration)
    - [Reading Environment Variables](#reading-environment-variables)
    - [Required Variables](#required-variables)
    - [Invalid Values](#invalid-values)
    - [Determining the Current Environment](#determining-the-current-environment)
- [Config Files](#config-files)
- [Accessing Configuration Values](#accessing-configuration-values)
- [Your Own Config Sections](#your-own-config-sections)
- [The Built-In Sections](#the-built-in-sections)
- [Debug Mode](#debug-mode)
- [The Base Path](#the-base-path)
- [Configuration in Tests](#configuration-in-tests)

<a name="introduction"></a>
## Introduction

All of Laravel Omega's configuration lives in one typed value, `laravel::config::Config`. It has a section for each part of the framework (`app`, `server`, `session`, `cache`, `database`, `cors`, `logging` and `inertia`), and room for sections of your own, such as your third-party credentials.

Every setting is a typed field rather than a string key, so the compiler checks your configuration for you. And config files are plain Rust functions, so you can use the same types and tools as the rest of your application.

<a name="environment-configuration"></a>
## Environment Configuration

It's often helpful to have different configuration values depending on where your application runs. For example, you may want a different session driver locally than on your production server.

Laravel Omega reads your environment variables along with the `.env` file in the working directory. A fresh application includes a `.env.example` file with the most common variables, which you copy to `.env` when you set up the application. Variables already set in your environment take precedence over those in `.env`.

> [!NOTE]
> Creating an application never changes the process's environment. Only the synchronous `Application::run` entry point loads `.env` into the process, before starting the runtime, for libraries that read environment variables directly.

> [!WARNING]
> Your `.env` file should not be committed to source control, since each developer and server may need a different environment, and it contains secrets such as your encryption key.

<a name="reading-environment-variables"></a>
### Reading Environment Variables

Every config file receives the environment as a `laravel::config::Env`. Its `get` method parses a variable into whatever type you ask for, returning `None` when the variable is missing or empty, so you can follow it with a default:

```rust
let lifetime: u64 = env.get("SESSION_LIFETIME").unwrap_or(120);
let driver = env.get("SESSION_DRIVER").unwrap_or(Driver::File);
let domain: Option<String> = env.get("SESSION_DOMAIN");
```

Any type that implements `FromStr` can be read. Booleans are a little more forgiving than Rust's own parsing, accepting `true` and `false` in any case, as well as `1` and `0`, `on` and `off`, and `yes` and `no`. As in PHP Laravel, `null` and `empty` mean no value, so `SESSION_DOMAIN=null` is the same as leaving it out. Matching quotes around a value are removed, so `APP_NAME="My App"` is `My App`, even when a tool such as `docker run --env-file` passes the quotes along.

In `.env`, unquoted and double-quoted values may refer to other variables as `$NAME` or `${NAME}`, which become empty when the variable isn't set. So put a value that contains a `$`, such as a password, in single quotes:

```ini
DATABASE_URL='postgres://app:s3cr$t@127.0.0.1/app'
```

<a name="required-variables"></a>
### Required Variables

Some variables your application simply can't run without, such as an API key. Read those with `require` instead of `get`:

```rust
let stripe_key: String = env.require("STRIPE_KEY");
```

When the variable is missing or empty, Laravel Omega records the problem and the application refuses to start, listing it along with any [invalid values](#invalid-values). That way, you find out when you deploy rather than on the first request that needs the key. Until then, the type's default stands in for the value, so the rest of your configuration can still load.

<a name="invalid-values"></a>
### Invalid Values

Reading an invalid value, such as `APP_DEBUG=maybe`, returns `None` and records the problem, so the rest of your configuration can still load. Once every config file has run, the application refuses to start and lists every invalid variable at once:

```text
The environment is invalid:
  - `APP_DEBUG` is set to `maybe`, which is invalid: provided string was not `true` or `false`
  - `SESSION_LIFETIME` is set to `forever`, which is invalid: invalid digit found in string
```

An unknown `SESSION_DRIVER`, such as `reddis`, stops startup too. It's checked after packages [register their drivers](session.md#session-stores-of-your-own), so their names are accepted. Likewise, `CACHE_STORE` must name a [cache store](cache.md#configuration) by the time the application has booted.

<a name="determining-the-current-environment"></a>
### Determining the Current Environment

The current environment comes from the `APP_ENV` variable, and is available as the `Environment` enum in `config.app.env`:

```rust
use laravel::config::app::Environment;

if config.app.env.is_local() {
    // ...
}

if matches!(config.app.env, Environment::Local | Environment::Staging) {
    // ...
}
```

`Environment` has `Local`, `Testing`, `Staging` and `Production` (the default) variants, and any other name becomes `Environment::Other(name)`.

<a name="config-files"></a>
## Config Files

Each section's `from_env` method reads its environment variables over defaults close to PHP Laravel's (the [differences are listed here](coming-from-laravel.md#behavior-that-differs)), so most applications need very little configuration. When you do want to change something, write a config file: a function that takes the environment and returns the section.

For example, to store sessions in files rather than cookies unless `SESSION_DRIVER` says otherwise:

```rust
// src/config/session.rs
use laravel::config::Env;
use laravel::config::session::{Driver, Session};

pub fn config(env: &Env) -> Session {
    Session {
        driver: env.get("SESSION_DRIVER").unwrap_or(Driver::File),
        ..Session::from_env(env)
    }
}
```

The `..Session::from_env(env)` at the end fills in every other field from the environment and its defaults, so you only write what you're changing. Gather your config files in `src/config/mod.rs`, where the skeleton already configures its cache stores, CORS and database connections:

```rust
// src/config/mod.rs
use laravel::config::{Config, Env};

mod cache;
mod cors;
mod database;
mod session;

pub fn configure(config: &mut Config, env: &Env) {
    config.cache = cache::config(env);
    config.cors = cors::config();
    config.database = database::config(env);
    config.session = session::config(env);
}
```

The skeleton declares this module in `src/lib.rs` and registers it in `src/app.rs`:

```rust
use crate::config;

Application::configure()
    .with_config(config::configure)
```

Config files run after every [service provider](providers.md) sets its defaults, so your application always has the last word.

<a name="accessing-configuration-values"></a>
## Accessing Configuration Values

Like PHP Laravel's `config` helper, `laravel::config()` returns the configuration from anywhere in your application: handlers, middleware, console commands, or [`app.scope(..)`](context.md#working-outside-a-request). Its keys are fields, so a typo doesn't compile:

```rust
let name = &laravel::config().app.name;
let lifetime = laravel::config().session.lifetime;
```

Service providers run during setup, before the application is ready, so they're handed configuration explicitly instead. Their `config` method receives `&mut Config` and the `Env` to set defaults, and `register` and `boot` read the final configuration through `app.config()`.

<a name="your-own-config-sections"></a>
## Your Own Config Sections

Like PHP Laravel's `config/services.php`, your application can have sections of its own. A section is just a type. Derive `Section`, and name the environment variable each field is read from:

```rust
// src/config/services.rs
use std::time::Duration;

use laravel::config::Section;

#[derive(Clone, Section)]
pub struct Services {
    /// Stripe's secret key.
    #[env("STRIPE_KEY", required)]
    pub stripe_key: String,

    /// The domain Mailgun sends from, if the application sends mail.
    #[env("MAILGUN_DOMAIN")]
    pub mailgun_domain: Option<String>,

    /// How long to wait for a third-party API before giving up.
    #[env("SERVICES_TIMEOUT", seconds, default = 10)]
    pub timeout: Duration,
}
```

That's all there is to it. Laravel Omega finds the sections in your application's library, as it does [service functions](container.md#service-functions), and reads them from the environment before your config files run. Declare the module with `mod` so it's compiled.

`STRIPE_KEY` is [required](#required-variables), so the application won't start without it, and an invalid `SERVICES_TIMEOUT` is [listed](#invalid-values) with the other invalid variables. A field without a variable, or without a value in the environment, takes its `default`, or its type's default.

Each field's `#[env(..)]` takes the variable's name, then any of these:

| Option | Reads |
| --- | --- |
| `"NAME", "FALLBACK"` | The first of several variables that's set, such as `#[env("RUST_LOG", "LOG_LEVEL")]` |
| `required` | One variable the application can't start without |
| `seconds`, `minutes` | A whole number, as a `Duration` |
| `separator = ","` | A list of strings, each trimmed, leaving out empty items |
| `with = function` | The value a `fn(&Env) -> Option<T>` works out, such as from several variables |
| `default = ..` | The field's default, such as `8000`. A string literal converts into the field's type, as `"127.0.0.1"` does for a `String` or a `PathBuf` |

A field without `#[env(..)]` isn't read from the environment, and `#[section(default = ..)]` gives it a default. The derive also writes the section's `Default`, and a `from_env` function whose documentation lists every variable, so don't derive or implement `Default` yourself.

> [!NOTE]
> The prelude brings in the `Section` type for handler arguments, but not the derive. Import `laravel::config::Section` where you declare a section, so the `config::` reads at the top of the file.

Then accept it as a handler argument with `Section`, or read it from the configuration:

```rust
use laravel::config::Section;

async fn checkout(services: Section<Services>) -> laravel::Result<Redirect> {
    let stripe = Stripe::new(&services.stripe_key);
    stripe.charge(2_000).await?;

    Ok(Redirect::back())
}

let stripe_key = &laravel::config().section::<Services>().stripe_key;  // panics if it was never set
let services = laravel::config().get::<Services>().cloned();          // an Option
```

To change a single setting in a section, such as a package's, use `section_mut` in a config file. The section must implement `Clone`:

```rust
config.section_mut::<InspireConfig>().header = false;
```

Like `get`, `get_mut` returns an `Option` instead of panicking.

A section you'd rather build yourself, such as one whose value depends on several others, doesn't need the derive. Set it in a config file instead:

```rust
pub fn configure(config: &mut Config, env: &Env) {
    config.set(Billing {
        currency: env.get("BILLING_CURRENCY").unwrap_or_else(|| "usd".to_owned()),
    });
}
```

<a name="the-built-in-sections"></a>
## The Built-In Sections

Here are the variables Laravel Omega's own sections read, along with their defaults.

**`config.app`**

| Field | Variable | Default |
| --- | --- | --- |
| `name` | `APP_NAME` | `Laravel` |
| `env` | `APP_ENV` | `production` |
| `debug` | `APP_DEBUG` | `false` |
| `url` | `APP_URL` | `http://localhost` |
| `key` | `APP_KEY` | none: run `cargo run -- key:generate` |
| `previous_keys` | `APP_PREVIOUS_KEYS`, comma-separated | none |
| `cipher` | `APP_CIPHER` | `AES-256-CBC` |
| `signed_url_ignore` | `APP_SIGNED_URL_IGNORE`, comma-separated | none |
| `base_path` | `APP_BASE_PATH` | `.`, the working directory |
| `laravel_cloud` | `LARAVEL_CLOUD`, set by Laravel Cloud | `false` |

**`config.server`**

| Field | Variable | Default |
| --- | --- | --- |
| `host` | `SERVER_HOST` | `127.0.0.1` |
| `port` | `SERVER_PORT` | `8000` |
| `shutdown_timeout` | `SERVER_SHUTDOWN_TIMEOUT`, in seconds | 20 seconds |
| `max_file_uploads` | `SERVER_MAX_FILE_UPLOADS`, PHP's `max_file_uploads` | `20` |
| `max_input_vars` | `SERVER_MAX_INPUT_VARS`, PHP's `max_input_vars`, for form bodies | `1000` |

See [Serving Your Application](console.md#serving-your-application).

**`config.session`**

| Field | Variable | Default |
| --- | --- | --- |
| `driver` | `SESSION_DRIVER` | `cookie` |
| `lifetime` | `SESSION_LIFETIME`, in minutes | 120 minutes |
| `expire_on_close` | `SESSION_EXPIRE_ON_CLOSE` | `false` |
| `encrypt` | `SESSION_ENCRYPT` | `false` |
| `files` | | `storage/framework/sessions` |
| `connection` | `SESSION_CONNECTION` | the default database connection |
| `table` | `SESSION_TABLE` | `sessions` |
| `lottery` | | 2 in 100 |
| `cookie` | `SESSION_COOKIE` | the app's name, as `my_app_session` |
| `path` | `SESSION_PATH` | `/` |
| `domain` | `SESSION_DOMAIN` | none |
| `secure` | `SESSION_SECURE_COOKIE` | when `APP_URL` is `https` |
| `http_only` | `SESSION_HTTP_ONLY` | `true` |
| `same_site` | `SESSION_SAME_SITE` | `lax` |

**`config.cache`**

| Field | Variable | Default |
| --- | --- | --- |
| `default` | `CACHE_STORE` | `memory` |
| `prefix` | `CACHE_PREFIX` | the app's name, as `my_app_cache_` |
| `stores` | `DB_CACHE_CONNECTION`, `DB_CACHE_TABLE`, `DB_CACHE_LOCK_CONNECTION` and `DB_CACHE_LOCK_TABLE`, for the `database` store | `memory`, `database`, `null`, and `failover` over `database` then `memory` |

See [Cache](cache.md#configuration).

**`config.database`**: see [Database](database.md#configuration).

**`config.logging`**: see [Logging](logging.md#configuration).

**`config.cors`**: see [CORS](routing.md#cors).

**`config.inertia`**

| Field | Variable | Default |
| --- | --- | --- |
| `ssr` | `INERTIA_SSR` | `false` |

<a name="debug-mode"></a>
## Debug Mode

The `debug` option, from `APP_DEBUG`, determines how much information about an error is shown to the user. With debug mode on, server errors render a detailed page with the error, its causes, the route and the request. Debug mode also picks up changes to [the root view](inertia.md#the-root-view), your Vite manifest and whether Vite's development server is running, rather than reading them once. You'll want it on during local development.

> [!WARNING]
> In production, `APP_DEBUG` should always be `false`. Debug pages can expose sensitive details about your application to its users.

<a name="the-base-path"></a>
## The Base Path

Laravel Omega finds your `public`, `storage` and `resources` directories in your application's base path, `config.app.base_path`. By default, that's the directory your application was started from, so `cargo run` from your project's root needs no configuration.

In production, a process manager may start your application from somewhere else. Tell Laravel Omega where its files are with `APP_BASE_PATH`:

```ini
APP_BASE_PATH=/srv/my-app
```

> [!NOTE]
> `.env` is always read from the working directory, even when it sets `APP_BASE_PATH`. If you start elsewhere, set `APP_BASE_PATH` in the process environment, or choose the application's root as the working directory, such as with systemd's `WorkingDirectory=` or a container's `WORKDIR`.

Every other path Laravel Omega uses is resolved against the base path, including relative paths you give [`File`](responses.md#files). To build paths of your own, use the `app` section's helpers:

```rust
let invoice = config.app.storage_path("app/invoices/1234.pdf");
let logo = config.app.public_path("images/logo.svg");
let view = config.app.resource_path("views/app.html");
```

<a name="configuration-in-tests"></a>
## Configuration in Tests

Tests often need specific configuration. Rather than changing the process's environment, which every concurrently running test shares, give the application an environment of its own with `with_env`:

```rust
use laravel::config::Env;

let key = laravel::crypt::Encrypter::generate_key(laravel::crypt::Cipher::Aes256Cbc);

let app = Application::configure()
    .with_env(Env::from_iter([("SESSION_DRIVER", "memory"), ("APP_KEY", key.as_str())]))
    .with_config(config::configure)
    .create();
```

An application given an environment this way ignores the process's environment and your `.env` file, so the test behaves the same on every machine.
