# Configuration

- [Introduction](#introduction)
- [Environment configuration](#environment-configuration)
    - [Reading environment variables](#reading-environment-variables)
    - [Required variables](#required-variables)
    - [Invalid values](#invalid-values)
    - [Determining the current environment](#determining-the-current-environment)
- [Config files](#config-files)
- [Accessing configuration values](#accessing-configuration-values)
- [Your own config sections](#your-own-config-sections)
- [The built-in sections](#the-built-in-sections)
- [Debug mode](#debug-mode)
- [The base path](#the-base-path)
- [Configuration in tests](#configuration-in-tests)

<a name="introduction"></a>
## Introduction

All of Laravel Omega's configuration lives in one typed value, `laravel::config::Config`. It has a section for each part of the framework (`app`, `server`, `session`, `cache`, `filesystems`, `database`, `queue`, `redis`, `cors`, `hashing`, `logging`, `opentelemetry`, and `inertia`), and it has room for sections of your own, such as your third-party credentials.

Every setting is a typed field rather than a string key, so the compiler catches a misspelled setting. Config files are plain Rust functions, so they can use the same types and functions as the rest of your application.

<a name="environment-configuration"></a>
## Environment configuration

Your application often needs different configuration depending on where it runs. For example, you may want a different session driver locally than on your production server.

Laravel Omega reads your environment variables along with the `.env` file in the working directory. A fresh application includes a `.env.example` file with the most common variables, which you copy to `.env` when you set up the application. Variables already set in your environment take precedence over those in `.env`.

> [!NOTE]
> Creating an application never changes the process's environment. Only the synchronous `Application::run` entry point loads `.env` into the process, before starting the runtime, for libraries that read environment variables directly.

> [!WARNING]
> Don't commit your `.env` file to source control. Each developer and server may need a different environment, and the file contains secrets such as your encryption key.

<a name="reading-environment-variables"></a>
### Reading environment variables

Every config file receives the environment as a `laravel::config::Env`. Its `get` method parses a variable into the type you ask for. It returns `None` when the variable is missing or empty, so you can follow it with a default:

```rust
let lifetime: u64 = env.get("SESSION_LIFETIME").unwrap_or(120);
let driver = env.get("SESSION_DRIVER").unwrap_or(Driver::File);
let domain: Option<String> = env.get("SESSION_DOMAIN");
```

`get` reads any type that implements `FromStr`. Booleans accept more spellings than Rust's own parsing: `true` and `false` in any case, `1` and `0`, `on` and `off`, and `yes` and `no`. `null` and `empty` mean no value, so `SESSION_DOMAIN=null` is the same as leaving the variable out. Laravel Omega removes matching quotes around a value, so `APP_NAME="My App"` is `My App`, even when a tool such as `docker run --env-file` passes the quotes along.

In `.env`, unquoted and double-quoted values can refer to other variables as `$NAME` or `${NAME}`. A reference to a variable that isn't set becomes empty. Put a value that contains a `$`, such as a password, in single quotes:

```ini
DATABASE_URL='postgres://app:s3cr$t@127.0.0.1/app'
```

<a name="required-variables"></a>
### Required variables

Read a variable your application can't run without, such as an API key, with `require` instead of `get`:

```rust
let stripe_key: String = env.require("STRIPE_KEY");
```

When the variable is missing or empty, Laravel Omega records the problem, and the application refuses to start. The startup error lists the variable along with any [invalid values](#invalid-values), so you find out when you deploy rather than on the first request that needs the key. Until then, `require` returns the type's default, so the rest of your configuration can still load.

<a name="invalid-values"></a>
### Invalid values

Reading an invalid value, such as `APP_DEBUG=maybe`, returns `None` and records the problem, so the rest of your configuration can still load. After every config file runs, the application refuses to start and lists every invalid variable at once:

```text
the environment is invalid:
  - `APP_DEBUG` is set to `maybe`, which is invalid: provided string was not `true` or `false`
  - `SESSION_LIFETIME` is set to `forever`, which is invalid: invalid digit found in string
```

An unknown `SESSION_DRIVER`, such as `reddis`, also stops startup. Laravel Omega checks it after packages [register their drivers](session.md#session-stores-of-your-own), so a package's driver names are valid. `CACHE_STORE` must likewise name a [cache store](cache.md#configuration) by the time the application boots.

<a name="determining-the-current-environment"></a>
### Determining the current environment

The current environment comes from the `APP_ENV` variable and is available as the `Environment` enum in `config.app.env`:

```rust
use laravel::config::app::Environment;

if config.app.env.is_local() {
    // ...
}

if matches!(config.app.env, Environment::Local | Environment::Staging) {
    // ...
}
```

`Environment` has `Local`, `Testing`, `Staging`, and `Production` variants, and `Production` is the default. Any other name becomes `Environment::Other(name)`.

<a name="config-files"></a>
## Config files

Each section's `from_env` method reads its environment variables over the section's `Default` values. To change a setting, write a config file, which is a function that takes the environment and returns the section.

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

The `..Session::from_env(env)` at the end fills in every other field from the environment and its defaults, so you only write what you're changing. Gather your config files in `src/config/mod.rs`, where the skeleton already configures its cache stores, CORS, and database connections:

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

Config files run after every [service provider](providers.md) sets its defaults, so your application's values override the providers' values.

<a name="accessing-configuration-values"></a>
## Accessing configuration values

`laravel::config()` returns the configuration anywhere in your application: handlers, middleware, console commands, and [`app.scope(..)`](context.md#working-outside-a-request). Its keys are fields, so a typo doesn't compile:

```rust
let name = &laravel::config().app.name;
let lifetime = laravel::config().session.lifetime;
```

Service providers run during setup, before the application is ready, so they receive configuration explicitly instead. A provider's `config` method receives `&mut Config` and the `Env` to set defaults. Its `register` and `boot` methods read the final configuration through `app.config()`.

<a name="your-own-config-sections"></a>
## Your own config sections

Your application can have config sections of its own. A section is an ordinary Rust type. Derive `Section`, and name the environment variable each field reads from:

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

Laravel Omega finds the sections in your application's library, as it does [service functions](container.md#service-functions), and reads them from the environment before your config files run. Declare the module with `mod` so the compiler includes it.

`STRIPE_KEY` is [required](#required-variables), so the application won't start without it. A config file that replaces the whole section with `config.set(Services { .. })` removes that requirement. The startup error [lists](#invalid-values) an invalid `SERVICES_TIMEOUT` with the other invalid variables. A field without a variable, or whose variable has no value, takes its `default` if it has one and its type's default otherwise.

Each field's `#[env(..)]` takes the variable's name, followed by any of these options:

| Option | Reads |
| --- | --- |
| `"NAME", "FALLBACK"` | The first of several variables that's set, such as `#[env("RUST_LOG", "LOG_LEVEL")]` |
| `required` | One variable the application can't start without |
| `seconds`, `minutes` | A whole number, as a `Duration` |
| `separator = ","` | A list of strings, each trimmed, leaving out empty items |
| `with = function` | The value a `fn(&Env) -> Option<T>` returns, such as one combined from several variables |
| `default = ..` | The field's default, such as `8000`. A string literal converts into the field's type, as `"127.0.0.1"` does for a `String` or a `PathBuf` |

Laravel Omega doesn't read a field without `#[env(..)]` from the environment. Give such a field a default with `#[section(default = ..)]`. The derive also writes the section's `Default` implementation and a `from_env` function whose documentation lists every variable, so don't derive or implement `Default` yourself.

> [!NOTE]
> The prelude brings in the `Section` type for handler arguments, but not the derive. Import `laravel::config::Section` where you declare a section, so the `config::` path appears at the top of the file.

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
## The built-in sections

These tables list the variables Laravel Omega's own sections read, along with their defaults.

`config.app` reads these variables:

| Field | Variable | Default |
| --- | --- | --- |
| `name` | `APP_NAME` | `Laravel` |
| `env` | `APP_ENV` | `production` |
| `debug` | `APP_DEBUG` | `false` |
| `url` | `APP_URL` | `http://localhost` |
| `key` | `APP_KEY` | none. Run `cargo run -- key:generate` |
| `previous_keys` | `APP_PREVIOUS_KEYS`, comma-separated | none |
| `cipher` | `APP_CIPHER` | `AES-256-CBC` |
| `signed_url_ignore` | `APP_SIGNED_URL_IGNORE`, comma-separated | none |
| `base_path` | `APP_BASE_PATH` | `.`, the working directory |
| `laravel_cloud` | `LARAVEL_CLOUD`, set by Laravel Cloud | `false` |

`config.server` reads these variables:

| Field | Variable | Default |
| --- | --- | --- |
| `host` | `SERVER_HOST` | `127.0.0.1` |
| `port` | `SERVER_PORT` | `8000` |
| `shutdown_timeout` | `SERVER_SHUTDOWN_TIMEOUT`, in seconds | 20 seconds |
| `max_file_uploads` | `SERVER_MAX_FILE_UPLOADS`, files per request | `20` |
| `max_input_vars` | `SERVER_MAX_INPUT_VARS`, fields other than files per form body | `1000` |

[Serving your application](console.md#serving-your-application) explains how the server uses them.

`config.session` reads these variables:

| Field | Variable | Default |
| --- | --- | --- |
| `driver` | `SESSION_DRIVER` | `cookie` |
| `lifetime` | `SESSION_LIFETIME`, in minutes | 120 minutes |
| `expire_on_close` | `SESSION_EXPIRE_ON_CLOSE` | `false` |
| `encrypt` | `SESSION_ENCRYPT` | `false` |
| `files` | | `storage/framework/sessions` |
| `connection` | `SESSION_CONNECTION` | the default database or Redis connection |
| `table` | `SESSION_TABLE` | `sessions` |
| `lottery` | | 2 in 100 |
| `cookie` | `SESSION_COOKIE` | the app's name, as `my_app_session` |
| `path` | `SESSION_PATH` | `/` |
| `domain` | `SESSION_DOMAIN` | none |
| `secure` | `SESSION_SECURE_COOKIE` | when `APP_URL` is `https` |
| `http_only` | `SESSION_HTTP_ONLY` | `true` |
| `same_site` | `SESSION_SAME_SITE` | `lax` |

`config.cache` reads these variables:

| Field | Variable | Default |
| --- | --- | --- |
| `default` | `CACHE_STORE` | `memory` |
| `prefix` | `CACHE_PREFIX` | the app's name, as `my_app_cache_` |
| `limiter` | `CACHE_LIMITER` | none, so the [rate limiter](rate-limiting.md) counts in the default store |
| `stores` | `DB_CACHE_CONNECTION`, `DB_CACHE_TABLE`, `DB_CACHE_LOCK_CONNECTION` and `DB_CACHE_LOCK_TABLE`, for the `database` store. `REDIS_CACHE_CONNECTION` and `REDIS_CACHE_LOCK_CONNECTION`, for the `redis` store | `memory`, `database`, `redis`, `discard`, and `failover` over `database` then `memory` |

[Cache](cache.md#configuration) describes the stores.

`config.hashing` reads this variable:

| Field | Variable | Default |
| --- | --- | --- |
| `rounds` | `BCRYPT_ROUNDS`, between 4 and 31 | `12` |

[Hashing](hashing.md#configuration) explains the rounds.

`config.queue` reads these variables:

| Field | Variable | Default |
| --- | --- | --- |
| `default` | `QUEUE_CONNECTION` | `database` |
| `connections` | `DB_QUEUE_CONNECTION`, `DB_QUEUE_TABLE` and `DB_QUEUE`, for the `database` connection. `REDIS_QUEUE_CONNECTION` and `REDIS_QUEUE`, for the `redis` connection. `AWS_DEFAULT_REGION`, `SQS_PREFIX`, `SQS_SUFFIX`, `SQS_QUEUE`, `AWS_ENDPOINT_URL_SQS`, `SQS_OVERFLOW_ENABLED`, `SQS_OVERFLOW_STORE`, and the AWS credentials, for the `sqs` connection. `LARAVEL_CLOUD_MANAGED_QUEUES_CONFIG`, `LARAVEL_CLOUD_LOG_SOCKET`, and the `CLOUD_QUEUE_OVERFLOW_*` variables, for the `cloud` connection | `database`, `redis`, `sqs`, `sync`, and `discard`, and `cloud` on Laravel Cloud |
| `failed` | `DB_QUEUE_FAILED_CONNECTION` and `DB_QUEUE_FAILED_TABLE` | The `failed_jobs` table on the default connection |

[Queues](queues.md#configuration) describes the connections and failed jobs.

[Database](database.md#configuration) covers `config.database`, [Redis](redis.md#configuration) covers `config.redis`, [Logging](logging.md#configuration) covers `config.logging`, [Tracing](tracing.md#exporting-traces) covers `config.opentelemetry`, and [CORS](routing.md#cors) covers `config.cors`.

`config.inertia` reads this variable:

| Field | Variable | Default |
| --- | --- | --- |
| `ssr` | `INERTIA_SSR` | `false` |

<a name="debug-mode"></a>
## Debug mode

The `debug` option, read from `APP_DEBUG`, controls how much detail about an error the user sees. With debug mode on, server errors render a detailed page with the error, its causes, the route, and the request. Debug mode also picks up changes to [the root view](inertia.md#the-root-view), your Vite manifest, and whether Vite's development server is running, rather than reading them once. You'll want it on during local development.

> [!WARNING]
> Always set `APP_DEBUG` to `false` in production. Debug pages can show your users sensitive details about your application.

<a name="the-base-path"></a>
## The base path

Laravel Omega finds your `public`, `storage`, and `resources` directories in your application's base path, `config.app.base_path`. By default, the base path is the directory your application starts from, so running `cargo run` from your project's root needs no configuration.

In production, a process manager may start your application from somewhere else. Tell Laravel Omega where its files are with `APP_BASE_PATH`:

```ini
APP_BASE_PATH=/srv/my-app
```

> [!NOTE]
> Laravel Omega always reads `.env` from the working directory, even when `.env` sets `APP_BASE_PATH`. If you start the application elsewhere, set `APP_BASE_PATH` in the process environment, or make the application's root the working directory, such as with systemd's `WorkingDirectory=` or a container's `WORKDIR`.

Laravel Omega resolves every other path it uses against the base path, including relative paths you give [`File`](responses.md#files). To build paths of your own, use the `app` section's helpers:

```rust
let invoice = config.app.storage_path("app/invoices/1234.pdf");
let logo = config.app.public_path("images/logo.svg");
let view = config.app.resource_path("views/app.html");
```

<a name="configuration-in-tests"></a>
## Configuration in tests

Tests often need specific configuration. Every test that runs concurrently shares the process's environment, so rather than changing it, give the application an environment of its own. `for_testing` gives it a fixed one, with a fresh key and sessions and the cache in memory, and `with_env` adds or replaces a variable:

```rust
let app = Application::configure()
    .for_testing(env!("CARGO_MANIFEST_DIR"))
    .with_env("SESSION_LIFETIME", "5")
    .with_config(config::configure)
    .create();
```

An application configured this way ignores the process's environment and your `.env` file, so the test behaves the same on every machine. To start from an empty environment instead, pass an `Env` to `replace_env`. [Testing](testing.md#configuring-your-tests) lists the variables `for_testing` sets.
