# Configuration

- [Introduction](#introduction)
- [Environment Configuration](#environment-configuration)
    - [Reading Environment Variables](#reading-environment-variables)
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

Every setting is a field with a type, rather than a string key, so the compiler checks your configuration for you. Config files are plain Rust functions, so you can use the same types and tools as the rest of your application.

<a name="environment-configuration"></a>
## Environment Configuration

It's often helpful to have different configuration values for the environment your application runs in: you may want a different session driver locally than on your production server, for example.

Laravel Omega combines the process's environment with the `.env` file in the working directory. A fresh application includes a `.env.example` file with the most common variables; copy it to `.env` when you set up the application. Variables that are already set in your environment take precedence over those in `.env`. Creating an application reads these values without changing the process's environment. The synchronous `Application::run` entry point also loads `.env` into the process before starting the runtime, for libraries that read environment variables directly.

> [!WARNING]
> Your `.env` file should not be committed to source control, since each developer and server may need a different environment, and it contains secrets such as your encryption key.

<a name="reading-environment-variables"></a>
### Reading Environment Variables

The environment is a value of its own, `laravel::config::Env`, which is passed to every config file. Its `get` method parses a variable into whatever type you ask for, and returns `None` when the variable is missing or empty, so a default can follow:

```rust
let lifetime: u64 = env.get("SESSION_LIFETIME").unwrap_or(120);
let driver = env.get("SESSION_DRIVER").unwrap_or(Driver::File);
let domain: Option<String> = env.get("SESSION_DOMAIN");
```

Any type that implements `FromStr` can be read. Booleans are a little more forgiving than Rust's own parsing: besides `true` and `false`, in any case, they accept `1` and `0`, `on` and `off`, and `yes` and `no`. As in PHP Laravel, `null` and `empty` mean no value, so the `SESSION_DOMAIN=null` you may know from PHP Laravel's `.env` is the same as leaving it out. Matching quotes around a value are removed too, so `APP_NAME="My App"` is `My App` even when a tool such as `docker run --env-file` passes the quotes along.

In `.env`, `$NAME` and `${NAME}` in unquoted and double-quoted values are replaced by the variable `NAME`, or by nothing when it isn't set. Put a value that contains a `$`, such as a password, in single quotes:

```ini
DATABASE_URL='postgres://app:s3cr$t@127.0.0.1/app'
```

<a name="invalid-values"></a>
### Invalid Values

Reading an invalid value, such as `APP_DEBUG=maybe`, returns `None` and records the problem. The default applies while the remaining configuration loads. Once every config file has run, the application refuses to start, and tells you about every invalid variable at once:

```text
The environment is invalid:
  - `APP_DEBUG` is set to `maybe`, which is invalid: provided string was not `true` or `false`
  - `SESSION_LIFETIME` is set to `forever`, which is invalid: invalid digit found in string
```

Session driver names are validated after [driver registration](session.md#session-stores-of-your-own). An unregistered `SESSION_DRIVER=reddis` still stops startup, but packages can register additional names without changing the framework. Likewise, `CACHE_STORE` must name a [cache store](cache.md#configuration) once the application boots.

<a name="determining-the-current-environment"></a>
### Determining the Current Environment

The current environment comes from the `APP_ENV` variable, and is available as `config.app.env`, an `Environment`:

```rust
use laravel::config::app::Environment;

if config.app.env.is_local() {
    // ...
}

if matches!(config.app.env, Environment::Local | Environment::Staging) {
    // ...
}
```

`Environment` has variants for `Local`, `Testing`, `Staging` and `Production` (the default), and any other name you choose is `Environment::Other(name)`.

<a name="config-files"></a>
## Config Files

Each section's `from_env` method reads its environment variables over defaults close to PHP Laravel's (where they differ is [listed here](coming-from-laravel.md#behavior-that-differs)), so most applications don't need to configure much. When you do want to change something, write a config file: a function that takes the environment and returns the section.

For example, to keep sessions in files unless `SESSION_DRIVER` says otherwise, rather than in cookies:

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

The `..Session::from_env(env)` at the end fills in every other field from the environment and its defaults, so you only write what you're changing. The application skeleton includes `src/config/cors.rs`; most other settings are covered by `.env` and the defaults. Gather your config files in `src/config/mod.rs`:

```rust
// src/config/mod.rs
use laravel::config::{Config, Env};

mod cors;
mod session;

pub fn configure(config: &mut Config, env: &Env) {
    config.cors = cors::config();
    config.session = session::config(env);
}
```

Declare the module in `src/lib.rs`, with `pub mod config;`, and register it with your application in `src/app.rs`:

```rust
use crate::config;

Application::configure()
    .with_config(config::configure)
```

Config files run after every [service provider](providers.md) has set its own defaults, so your application always has the last word.

<a name="accessing-configuration-values"></a>
## Accessing Configuration Values

Like PHP Laravel's `config` helper, `laravel::config()` returns the configuration from anywhere in your application, while it handles a request or in [`app.scope(..)`](context.md#working-outside-a-request). Its keys are fields, so a typo doesn't compile:

```rust
let name = &laravel::config().app.name;
let lifetime = laravel::config().session.lifetime;
```

Service providers participate in application setup and boot, where an application context is not guaranteed. Their `config` hook receives `&mut Config` and `&Env`; `register` and `boot` read final configuration through `app.config()`. Subsystems are configured through the registrar's mutable builders inside `register`. Handlers and middleware run inside an application context, so they use `laravel::config()`.

<a name="your-own-config-sections"></a>
## Your Own Config Sections

Like PHP Laravel's `config/services.php`, your application can have sections of its own. A section is just a type. Set it in a config file:

```rust
#[derive(Clone)]
pub struct Services {
    pub stripe_key: String,
}

pub fn configure(config: &mut Config, env: &Env) {
    config.set(Services {
        stripe_key: env.require("STRIPE_KEY"),
    });
}
```

Then take it as a handler argument with `Section`, or read it from the configuration:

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

To change one setting of a section, such as a package's, rather than replacing it, use `section_mut` in a config file. The section must implement `Clone`:

```rust
config.section_mut::<InspireConfig>().header = false;
```

`get_mut` is its twin returning an `Option`, like `get`.

`require` reads a variable the application can't run without. When it's missing, the application refuses to start, listing it with any [invalid values](#invalid-values), rather than failing on the first request that happens to need it.

<a name="the-built-in-sections"></a>
## The Built-In Sections

Here are the variables Laravel Omega's own sections read, and their defaults.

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
| `max_input_vars` | `SERVER_MAX_INPUT_VARS`, PHP's `max_input_vars`, for multipart forms | `1000` |

See [Serving Your Application](console.md#serving-your-application).

**`config.session`**

| Field | Variable | Default |
| --- | --- | --- |
| `driver` | `SESSION_DRIVER` | `cookie` |
| `lifetime` | `SESSION_LIFETIME`, in minutes | 120 minutes |
| `expire_on_close` | `SESSION_EXPIRE_ON_CLOSE` | `false` |
| `encrypt` | `SESSION_ENCRYPT` | `false` |
| `files` | | `storage/framework/sessions` |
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

The `debug` option, from `APP_DEBUG`, determines how much information about an error is shown to the user. With debug mode on, server errors render a detailed page with the error, its causes, the route and the request. Debug mode also picks up changes to [the root view](inertia.md#the-root-view), your Vite manifest and Vite's development server, instead of checking each once. You'll want it on in local development.

> [!WARNING]
> In production, `APP_DEBUG` should always be `false`. Debug pages can expose sensitive details about your application to its users.

<a name="the-base-path"></a>
## The Base Path

Your application's files live in a few conventional directories: `public`, `storage` and `resources`. Laravel Omega finds them in your application's base path, `config.app.base_path`, which is the directory your application was started from. When you run `cargo run` from your project's root, that's exactly right, and there's nothing to configure.

In production, your application may be started from somewhere else, such as by a process manager. Tell Laravel Omega where its files are with `APP_BASE_PATH`:

```ini
APP_BASE_PATH=/srv/my-app
```

> [!NOTE]
> `.env` is always read from the working directory, even when it sets `APP_BASE_PATH`. If you start elsewhere, set `APP_BASE_PATH` in the process environment, or choose the application's root as the working directory, such as with systemd's `WorkingDirectory=` or a container's `WORKDIR`.

Every path Laravel Omega uses is in the base path: static files, session files, the root view, Vite's files, the SSR bundle, and the relative paths you give [`File`](responses.md#files). To build paths of your own, use the `app` section's helpers:

```rust
let invoice = config.app.storage_path("app/invoices/1234.pdf");
let logo = config.app.public_path("images/logo.svg");
let view = config.app.resource_path("views/app.html");
```

<a name="configuration-in-tests"></a>
## Configuration in Tests

Tests often need specific configuration. Rather than changing the process's environment (which is shared by every test running at the same time), give the application an environment of its own with `with_env`:

```rust
use laravel::config::Env;

let key = laravel::crypt::Encrypter::generate_key(laravel::crypt::Cipher::Aes256Cbc);

let app = Application::configure()
    .with_env(Env::from_iter([("SESSION_DRIVER", "memory"), ("APP_KEY", key.as_str())]))
    .with_config(config::configure)
    .create();
```

An application given an environment this way never reads the process's environment or your `.env` file, so the test behaves the same on every machine.
