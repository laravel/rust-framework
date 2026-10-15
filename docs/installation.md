# Installation

- [Meet Laravel Omega](#meet-laravel)
    - [Why Laravel Omega?](#why-laravel)
- [Creating an application](#creating-an-application)
    - [Running the application](#running-the-application)
    - [Running in production](#running-in-production)
- [Next steps](#next-steps)

<a name="meet-laravel"></a>
## Meet Laravel Omega

Laravel Omega is a web application framework for Rust, with the expressive, elegant APIs you know from Laravel Classic. It handles what every web application needs, like routing, middleware, sessions, encryption, error handling, and testing, so you can focus on what your application does.

Laravel Omega is built on [Axum](https://docs.rs/axum), so any Axum extractor or Tower layer works in your application. Day to day, you'll use Laravel Omega's own router, request, middleware, and test client. When you need Axum directly, Laravel Omega re-exports it as `laravel::axum`.

<a name="why-laravel"></a>
### Why Laravel Omega?

If you love Laravel Classic, you'll recognize the pieces: service providers, a service container, `bootstrap/app.php`-style configuration, `abort(404)`, flash data, `once`, and HTTP tests that read like sentences. If you love Rust, you'll find those ideas expressed the way you'd expect:

- **Mistakes surface early.** Laravel Omega checks your routes when the application starts and lists every problem at once. A link to a handler you renamed doesn't compile.
- **Configuration is typed.** Settings are fields, not string keys. An invalid environment variable stops the application with an error that names the variable, instead of being ignored.
- **Costs are visible.** Nothing reads a request body unless something asks for it, and an `.await` marks every place that might.
- **It's compatible with Laravel Classic's encryption.** Laravel Omega encrypts data exactly as Laravel Classic does, so the two can share encrypted values.

<a name="creating-an-application"></a>
## Creating an application

New applications start from the `laravel-omega-skeleton` application skeleton, which pairs the framework with [Inertia](inertia.md), React, TypeScript, Tailwind, and [Vite Plus](https://viteplus.dev/).

You'll need Rust 1.99 or later and Node.js 22.18+ (on 22.x), 24.11+ (on 24.x), or 26+. For now, the projects depend on each other through sibling paths, so follow the [workspace setup](https://github.com/laravel/omega-workspace#setup) and work in `laravel-omega-skeleton` there. A standalone copy won't build without adjusting those dependencies.

From the skeleton's directory, create your `.env` file and generate an encryption key:

```shell
cp .env.example .env
cargo run -- key:generate
```

The `key:generate` command sets `APP_KEY` in your `.env` file. This key encrypts your cookies and sessions, so keep it secret. If you ever need to change it, follow the [key rotation guide](encryption.md#gracefully-rotating-encryption-keys).

> [!NOTE]
> The skeleton's library is always named `app`, whatever you call your project, much like Laravel Classic's `App` namespace. To rename your project, change the `name` in the `[package]` section of `Cargo.toml`.

<a name="running-the-application"></a>
### Running the application

Install your frontend dependencies, then start Laravel Omega and Vite Plus together:

```shell
npm install
npm run dev
```

Your application is now running at `http://127.0.0.1:8000`. When you change your Rust code or `.env`, the server rebuilds and restarts on its own, and any compile errors appear in the terminal. To run either process separately, use `npm run dev:server` or `npm run dev:vite`. Plain `cargo run` starts the application without watching for changes.

While Vite runs, it applies frontend edits in the browser through hot reloading, and the page refreshes when files in `resources/views/` change. Server-side rendering is off by default. To render pages on the server through Vite too, set `INERTIA_SSR=true` in `.env`.

To check your frontend's formatting, lint rules, and types, run `npm run check`, or `npm run check:fix` to apply fixes.

<a name="running-in-production"></a>
### Running in production

To try production mode, stop Vite, build your frontend assets, and run the application in release mode:

```shell
npm run build
cargo run --release
```

For SSR, set `INERTIA_SSR=true`, build with `npm run build:ssr` instead, and run `node bootstrap/ssr/app.js` alongside your application.

Start your application from its root directory, or tell it where its files are with [`APP_BASE_PATH`](configuration.md#the-base-path).

> [!WARNING]
> Before deploying, check that `APP_ENV` is `production` and `APP_DEBUG` is `false`. Debug pages are handy locally, but in production they expose your application's details.

The skeleton includes a [health route](routing.md#the-health-route) at `/up` for your load balancer, and the server [shuts down gracefully](console.md#stopping-gracefully), giving requests in progress time to finish.

<a name="next-steps"></a>
## Next steps

Start with these guides as you build your first routes:

- [Configuration](configuration.md)
- [Directory structure](structure.md)
- [Routing](routing.md)
- [Request lifecycle](lifecycle.md)
- [Testing](testing.md)
