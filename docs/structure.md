# Directory Structure

- [Introduction](#introduction)
- [The Root Directory](#the-root-directory)
- [The `src` Directory](#the-src-directory)
- [The `resources` Directory](#the-resources-directory)

<a name="introduction"></a>
## Introduction

The skeleton gives your routes, handlers, middleware and frontend files familiar places to live. It's a great starting point for applications large and small, but you're free to organize your modules however you like.

Here's everything a new application starts with:

```text
.
├── .env.example
├── .gitignore
├── Cargo.lock
├── Cargo.toml
├── README.md
├── package-lock.json
├── package.json
├── rustfmt.toml
├── tsconfig.json
├── vite.config.ts
├── public/
│   └── favicon.ico
├── resources/
│   ├── css/
│   │   └── app.css
│   ├── images/
│   │   ├── laravel.svg
│   │   └── sky.webp
│   ├── js/
│   │   ├── app.tsx
│   │   └── pages/
│   │       ├── Error.tsx
│   │       └── Welcome.tsx
│   └── views/
│       └── app.html
├── src/
│   ├── app.rs
│   ├── lib.rs
│   ├── main.rs
│   ├── testing.rs
│   ├── config/
│   │   ├── cache.rs
│   │   ├── cors.rs
│   │   ├── database.rs
│   │   └── mod.rs
│   ├── console/
│   │   ├── inspire.rs
│   │   └── mod.rs
│   ├── events/
│   │   └── mod.rs
│   ├── http/
│   │   ├── mod.rs
│   │   ├── handlers/
│   │   │   ├── mod.rs
│   │   │   └── welcome.rs
│   │   └── middleware/
│   │       ├── handle_inertia_requests.rs
│   │       └── mod.rs
│   ├── listeners/
│   │   └── mod.rs
│   └── routes/
│       ├── api.rs
│       ├── mod.rs
│       └── web.rs
├── storage/
│   ├── app/
│   ├── framework/
│   │   └── sessions/
│   └── logs/
└── tests/
    ├── api.rs
    └── welcome.rs
```

A few more appear once you start working, and Git ignores them all: `.env`, which you copy from `.env.example`, Vite's built assets in `public/build/`, the SSR bundle in `bootstrap/ssr/`, plus Cargo's `target/` and npm's `node_modules/`.

<a name="the-root-directory"></a>
## The Root Directory

| Path | What it holds |
| --- | --- |
| `Cargo.toml` | Your project's name and dependencies. Its library is always named `app`, so your code never mentions the project's name. |
| `.env` | Your [environment configuration](configuration.md#environment-configuration). |
| `src/` | Your application's Rust code. |
| `resources/` | Your frontend: page components, styles, images and the root view. |
| `public/` | Static files, such as your favicon and built assets, served as-is when no route matches. |
| `storage/app/` | Files your application keeps, such as its SQLite database. |
| `storage/framework/sessions/` | Session files, with the `file` session driver. |
| `storage/logs/` | Log files, with the `daily` [log channel](logging.md#channels). |
| `bootstrap/ssr/` | The server-side rendering bundle, built by `npm run build:ssr`. |
| `tests/` | Your [HTTP tests](testing.md). |

<a name="the-src-directory"></a>
## The `src` Directory

| Path | PHP Laravel's | What it holds |
| --- | --- | --- |
| `src/main.rs` | `artisan`, `public/index.php` | The binary, which serves your application or runs a [console command](console.md). |
| `src/app.rs` | `bootstrap/app.php`, `bootstrap/providers.php`, `app/Providers` | Configures your application: its config, commands, schedule, packages' [service providers](providers.md), routes and middleware. `app::configure()` returns the builder, and `app::create()` builds it. |
| `src/testing.rs` | `tests/TestCase.php` | Creates an isolated application for `#[laravel::test]`. Customize its test configuration here. |
| `src/config/` | `config/*.php` | Your [config files](configuration.md#config-files). A new application configures its cache stores, CORS and database connections here, and `.env` and Laravel Omega's defaults cover the rest. |
| `src/console/` | `app/Console/Commands`, `routes/console.php` | Your [console commands](console.md#writing-commands), such as the example `inspire` command, and the [schedule](scheduling.md) that runs them. |
| `src/events/` | `app/Events` | Your [events](events.md). |
| `src/listeners/` | `app/Listeners` | Their listeners, [discovered](events.md#discovering-tagged-listeners) by their `#[listener]` attribute. |
| `src/routes/web.rs` | `routes/web.php` | Web routes, with sessions, cookies and Inertia. |
| `src/routes/api.rs` | `routes/api.php` | API routes, prefixed with `/api` and stateless. |
| `src/http/handlers/` | `app/Http/Controllers` | Your [handlers](handlers.md): async functions, in a module per resource. |
| `src/http/middleware/` | `app/Http/Middleware` | Your [middleware](middleware.md), including `HandleInertiaRequests`, which shares data with every page. |

<a name="the-resources-directory"></a>
## The `resources` Directory

| Path | What it holds |
| --- | --- |
| `resources/views/app.html` | The [root view](inertia.md#the-root-view): the HTML document your pages render in. |
| `resources/js/app.tsx` | Your frontend's entry point, which starts Inertia. |
| `resources/js/pages/` | Your page components, such as `Welcome.tsx`, rendered by name from your handlers. |
| `resources/css/` | Your styles. |
| `resources/images/` | Images your pages import, bundled by Vite. |
