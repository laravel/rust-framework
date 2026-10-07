# Installation

- [Meet Laravel Omega](#meet-laravel)
    - [Why Laravel Omega?](#why-laravel)
- [Creating an Application](#creating-an-application)
    - [Running the Application](#running-the-application)
    - [Running in Production](#running-in-production)
- [Next Steps](#next-steps)

<a name="meet-laravel"></a>
## Meet Laravel Omega

Laravel Omega is a web application framework for Rust, with expressive, elegant APIs inspired by PHP Laravel. It takes care of the parts every web application needs (routing, middleware, sessions, encryption, error handling and testing) so you can focus on what makes your application yours.

Laravel Omega is built on [Axum](https://docs.rs/axum). Your handlers are Axum handlers, so any Axum extractor or Tower layer works in a Laravel Omega application. Day to day, though, you'll program against Laravel Omega's own API: its router, request, middleware, errors and test client. When you do need to reach underneath, Axum is re-exported as `laravel::axum`.

<a name="why-laravel"></a>
### Why Laravel Omega?

If you love PHP Laravel, you'll feel at home: service providers, a service container, `bootstrap/app.php`-style configuration, `abort(404)`, flash data, `once`, and HTTP tests that read like sentences. If you love Rust, you'll find those ideas expressed the way you'd expect:

- **Mistakes are caught early.** Routes are checked when the application starts, and every problem is listed at once. Service registration and resolution use separate types. Linking to a route whose handler you renamed doesn't compile either.
- **Configuration is typed.** There are no string keys to mistype: settings are fields, and an invalid environment variable stops the application with its name instead of being quietly ignored.
- **Costs are visible.** Nothing reads a request body unless something asks for it, and where it might, there's an `.await` to show it.
- **It's compatible with PHP Laravel where it counts.** Laravel Omega encrypts data exactly as PHP Laravel does, so the two can share encrypted values.

<a name="creating-an-application"></a>
## Creating an Application

New applications start from the `laravel-omega-skeleton` application skeleton. It pairs the framework with [Inertia](inertia.md), React, TypeScript, Tailwind and [Vite Plus](https://viteplus.dev/).

You'll need Rust 1.91 or later and Node.js 22.18+ on the 22.x line, 24.11+ on the 24.x line, or 26+. For now, the projects use sibling path dependencies: follow the [workspace setup](https://github.com/laravel/omega-workspace#setup), then work in `laravel-omega-skeleton`. A standalone copy won't build without adjusting those dependencies.

From the skeleton's directory, create your `.env` file and generate an encryption key:

```shell
cp .env.example .env
cargo run -- key:generate
```

The `key:generate` command sets `APP_KEY` in your `.env` file. The key encrypts your application's cookies and sessions, so keep it secret. If you need to change it later, follow the [key rotation guide](encryption.md#gracefully-rotating-encryption-keys).

> [!NOTE]
> The skeleton's library is always named `app`, whatever you call your project, much like PHP Laravel's `App` namespace. To rename your project, you only need to change the `name` in the `[package]` section of `Cargo.toml`.

<a name="running-the-application"></a>
### Running the Application

Install your frontend dependencies, then start Vite Plus and Laravel Omega in two terminals:

```shell
npm install
npm run dev
```

```shell
cargo run
```

The npm scripts use the project-local Vite Plus CLI. Run `npm run check` for frontend formatting, lint and type checks, or `npm run check:fix` to apply formatting and lint fixes.

Your application is now running at `http://127.0.0.1:8000`. While Vite runs, pages load their assets from it, and frontend edits appear through hot reloading. The Laravel Vite plugin refreshes the page when files under `resources/views/` change. SSR is off by default; set `INERTIA_SSR=true` in `.env` to also render pages on the server through Vite.

<a name="running-in-production"></a>
### Running in Production

Stop Vite before testing production mode. Without SSR, build your frontend assets and run the application in release mode:

```shell
npm run build
cargo run --release
```

For SSR, set `INERTIA_SSR=true` and use `npm run build:ssr` instead. Run `node bootstrap/ssr/app.js` in a separate terminal or managed process alongside the Rust application.

Start your application from its root directory, or tell it where its files are with [`APP_BASE_PATH`](configuration.md#the-base-path). Before deploying, make sure `APP_ENV` is `production` and `APP_DEBUG` is `false` in your environment. Debug pages help you diagnose failures locally, but expose application details in production.

The skeleton provides a [health route](routing.md#the-health-route) at `/up`. During [graceful shutdown](console.md#stopping-gracefully), the server gives requests in progress time to finish, up to the configured deadline.

To deploy to [Laravel Cloud](https://cloud.laravel.com), see [Deployment](deployment.md#laravel-cloud).

<a name="next-steps"></a>
## Next Steps

Start with these guides as you build your first routes:

- [Configuration](configuration.md)
- [Directory Structure](structure.md)
- [Routing](routing.md)
- [Request Lifecycle](lifecycle.md)
- [HTTP Tests](testing.md)
