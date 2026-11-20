# Installation

- [Meet Laravel](#meet-laravel)
- [Creating an application](#creating-an-application)
    - [Databases and migrations](#databases-and-migrations)
    - [Running the application](#running-the-application)
- [Running in production](#running-in-production)
    - [Health checks](#health-checks)
- [Deploying to Laravel Cloud](#deploying-to-laravel-cloud)
- [Next steps](#next-steps)

<a name="meet-laravel"></a>
## Meet Laravel

Laravel for Rust is a full-stack web application framework. It includes the routing, middleware, sessions, database tools, queues, and testing helpers that every web application needs, so you can spend your time on what your application does.

Laravel is built on [Axum](https://docs.rs/axum) and [Tokio](https://tokio.rs), which give it a solid, fully asynchronous foundation: a handful of threads can serve thousands of concurrent requests, and a request waiting on the database or another service never holds up the rest. On that foundation, Laravel adds a variety of full-stack features for building ambitious applications, from authentication and validation to queues, mail, notifications, and broadcasting.

<a name="creating-an-application"></a>
## Creating an application

Before you create your first Laravel application, install Rust and Node.js on your machine.

Laravel needs Rust 1.99 or later. If you don't have Rust yet, install it with [rustup](https://rustup.rs), Rust's official installer:

```shell
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
```

On Windows, download the installer from [rustup.rs](https://rustup.rs) instead. If you already have Rust, run `rustup update` to get the latest stable release.

Your application's frontend is built with Node.js. Download the LTS release from the [Node.js website](https://nodejs.org/en/download), which offers graphical installers for macOS and Windows.

Next, install the Laravel installer and create your application:

```shell
cargo install laravel-rust-cli
laravel-rust new example-app
```

Your new application comes set up with [Inertia](inertia.md), React, TypeScript, Tailwind, and [Vite Plus](https://viteplus.dev/). The installer also creates your `.env` file. From your application's directory, generate an encryption key:

```shell
cd example-app
cargo run -- key:generate
```

The `key:generate` command sets `APP_KEY` in your `.env` file. This key encrypts your cookies and sessions, so keep it secret. To change it later, follow the [key rotation guide](encryption.md#gracefully-rotating-encryption-keys).

Your `.env` file holds the settings that change between your machine and your servers, such as database URLs and API keys. Since it holds your secrets, don't commit it to source control. The [configuration guide](configuration.md) covers `.env` and the config files in `src/config/`.

> [!NOTE]
> The skeleton's library is always named `app`, whatever you call your project, so your imports start with `app::`. To rename your project, change the `name` in the `[package]` section of `Cargo.toml`.

<a name="databases-and-migrations"></a>
### Databases and migrations

Your application stores its users, queued jobs, and other data in a database, so set one up before you start the application. By default, your application uses a PostgreSQL database named `laravel` on your machine. Your `.env` file holds the database settings:

```ini
DB_CONNECTION=postgres
DATABASE_URL=postgres://postgres@127.0.0.1/laravel
```

You may change these defaults to suit your database. The [database guide](database.md#configuration) covers these settings in detail. Then run your [migrations](migrations.md) to create the `users`, `sessions`, and queue tables:

```shell
cargo run -- migrate
```

If the database doesn't exist yet, `migrate` offers to create it.

You may use SQLite or MySQL instead. In `Cargo.toml`, replace the `database-postgres` feature on `laravel-rust` with `database-sqlite` or `database-mysql`. Then point `.env` at your database:

```ini
DB_CONNECTION=sqlite
DATABASE_URL=sqlite://storage/app/database.sqlite?mode=rwc
```

The `?mode=rwc` option tells SQLite to create the file the first time your application connects. Your application's [migrations](migrations.md) work on every supported database.

<a name="running-the-application"></a>
### Running the application

Next, install your frontend dependencies with npm and start your application with `npm run dev`, which starts your application, a queue worker, and Vite Plus all at once:

```shell
npm install
npm run dev
```

Once the application starts, visit `http://127.0.0.1:8000` in your browser to see its welcome page. When you change your Rust code or `.env` file, your application rebuilds and restarts, and the page in your browser refreshes once the server is back.

While Vite runs, your frontend edits appear in the browser through hot reloading, and the page refreshes when you edit a template in `resources/views/`.

To check your frontend's formatting, lint rules, and types, run `npm run check`. To apply the fixes it can make, run `npm run check:fix`.

<a name="running-in-production"></a>
## Running in production

When you're ready to see how your application runs in production, stop Vite, build your frontend assets, and run the application in release mode:

```shell
npm run build
cargo run --release
```

If you use Inertia [server-side rendering](https://inertiajs.com/docs/v3/advanced/server-side-rendering), set `INERTIA_SSR=true` and build with `npm run build:ssr` instead. Then run `node bootstrap/ssr/app.js` alongside your application.

When you're ready to put your application on a server, the [deployment guide](deployment.md) walks you through building, configuring, and running it in production.

> [!WARNING]
> Before you deploy, check that `APP_ENV` is `production` and `APP_DEBUG` is `false`. With debug mode on, server errors render a page with the error, its causes, the route, and the request, for anyone to see.

<a name="health-checks"></a>
### Health checks

Load balancers and uptime monitors often need a way to tell whether your application is running. Your application answers these health checks at `/up`, which responds with a `200` once your application has started. The route is registered in `src/app.rs`, where you may change its path:

```rust
.with_routing(|routing, _| {
    routing
        .web(routes::web::routes)
        .api(routes::api::routes)
        .health("/up");
})
```

Point your load balancer or monitoring service at this URL. The [routing guide](routing.md#the-health-route) covers what the health route checks.

<a name="deploying-to-laravel-cloud"></a>
## Deploying to Laravel Cloud

When you're ready to put your Laravel Rust application in front of real users, [Laravel Cloud](https://laravel.com/cloud) is the best place to run it. Laravel Cloud is a fully managed deployment platform from the team behind Laravel. It deploys your application each time you push to Git and includes:

- [Autoscaling](https://laravel.com/cloud/docs/compute#autoscaling) that follows your traffic, and [scale-to-zero](https://laravel.com/cloud/docs/compute#scale-to-zero) when your application is idle, so you only pay for what you use
- [Preview environments](https://laravel.com/cloud/docs/preview-environments) for every pull request
- Managed [MySQL](https://laravel.com/cloud/docs/resources/databases/laravel-mysql) and [Postgres](https://laravel.com/cloud/docs/resources/databases/postgres) databases, and [Valkey](https://laravel.com/cloud/docs/resources/caches/valkey) caches
- [Managed queues](https://laravel.com/cloud/docs/queues) whose workers scale with the jobs waiting
- [Object storage](https://laravel.com/cloud/docs/resources/object-storage) for your application's files
- Managed [WebSocket servers](https://laravel.com/cloud/docs/resources/websockets)

To deploy your application, [get started with Laravel Cloud](https://laravel.com/cloud).

<a name="next-steps"></a>
## Next steps

Now that your application is running, you may be wondering what to learn next. Start with these guides to see how a Laravel application fits together:

- [Configuration](configuration.md)
- [Directory structure](structure.md)
- [Request lifecycle](lifecycle.md)

Once you're comfortable with the basics, you're ready to start building. These guides walk you through the pieces most applications use first, from defining routes and validating input to storing data and testing your work:

- [Routing](routing.md)
- [Validation](validation.md)
- [Database](database.md)
- [Models](models.md)
- [Inertia](inertia.md)
- [Testing](testing.md)
