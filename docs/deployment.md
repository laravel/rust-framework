# Deployment

- [Introduction](#introduction)
- [Laravel Cloud](#laravel-cloud)
    - [Building and Starting](#building-and-starting)
    - [Environment Variables](#environment-variables)
    - [What Laravel Omega Configures](#what-laravel-omega-configures)
    - [Domains](#domains)
    - [Health Checks](#health-checks)
    - [Stopping and Timeouts](#stopping-and-timeouts)
    - [Logs](#logs)

<a name="introduction"></a>
## Introduction

A Laravel Omega application is one binary. Build it in release mode, with your frontend assets, and run it from the application's root directory, or tell it where its files are with [`APP_BASE_PATH`](configuration.md#the-base-path). Run without a command, the binary serves the application. See [Running in Production](installation.md#running-in-production) for what to check before deploying anywhere.

<a name="laravel-cloud"></a>
## Laravel Cloud

[Laravel Cloud](https://cloud.laravel.com) runs Laravel Omega applications on its Rust runtime. Laravel Omega knows when it runs there, from the `LARAVEL_CLOUD=1` Cloud sets, and configures itself for it, so an application made from the skeleton deploys without changes.

<a name="building-and-starting"></a>
### Building and Starting

In your environment's deployment settings, build the frontend assets and the binary:

```shell
npm ci --audit false && npm run build && cargo build --release
```

There's no start command to set. Cloud deploys the release binary, which Cargo names after the `[package]` in your `Cargo.toml`, to `/var/www/bin`, and starts it from your application's directory, `/var/www/html`. Started without a command, the binary serves the application. The `target` directory isn't deployed, so commands you add yourself, such as background processes, use the binary's path:

```shell
/var/www/bin/my-app schedule:work
```

This builds the application without [SSR](inertia.md), which also needs its Node server running beside the application.

<a name="environment-variables"></a>
### Environment Variables

Your `.env` file isn't committed, so it isn't deployed. Set these in your environment's variables instead:

| Variable | Value |
| --- | --- |
| `APP_KEY` | A new key, from `cargo run -- key:generate --show`. Keep it secret. |
| `APP_ENV` | `production` |
| `APP_DEBUG` | `false` |
| `APP_URL` | The URL the environment is served at, such as `https://my-app-main-abc123.laravel.cloud` or your custom domain |

<a name="what-laravel-omega-configures"></a>
### What Laravel Omega Configures

On Laravel Cloud, Laravel Omega:

- **Listens where Cloud sends requests.** Cloud's proxy sends requests to the port in `PORT`, and its startup probes connect over IPv6, so the server listens on `[::]:$PORT`, which accepts IPv4 and IPv6 connections. `SERVER_HOST` and `SERVER_PORT` still win when you set them.
- **Trusts Cloud's proxies.** Requests reach your application through Cloud's load balancers, so their `X-Forwarded-*` headers are trusted: `request.ip()` is the client's address, and URLs use `https`. See [Trusting Proxies](middleware.md#trusting-proxies).

<a name="domains"></a>
### Domains

In production, your application only answers requests for the host in `APP_URL` and its subdomains; others get a `400 Bad Request`. See [Trusting Hosts](middleware.md#trusting-hosts).

Cloud builds an environment's `laravel.cloud` domain from the application's and environment's names, so renaming either changes the domain. Update `APP_URL` when that happens, or when you attach a custom domain, and redeploy. Until you do, Laravel Omega logs a warning naming the rejected host and `APP_URL`, at most once a minute:

```text
WARN laravel::http: Rejected a request for the untrusted host `my-app-new.laravel.cloud`: APP_URL is `https://my-app-old.laravel.cloud`. ...
```

If your application answers at several domains, such as its `laravel.cloud` domain and a custom one, list each with [`trust_hosts`](middleware.md#trusting-hosts).

<a name="health-checks"></a>
### Health Checks

The skeleton's [health route](routing.md#the-health-route) answers at `/up`, for any host, and with a `503` while the application can't boot. Point uptime monitors at it.

<a name="stopping-and-timeouts"></a>
### Stopping and Timeouts

During a deployment, or when scaling down, Cloud sends the old instances `SIGTERM`, and stops any process still running after the environment's graceful shutdown timeout. Laravel Omega [stops gracefully](console.md#stopping-gracefully): requests in progress get `SERVER_SHUTDOWN_TIMEOUT` seconds, 20 by default, to finish. Keep it below the environment's graceful shutdown timeout.

Cloud's proxy has a request timeout of its own, which instances see as `NGINX_HTTP_TIMEOUT`, in seconds. A request that takes longer fails at the proxy, while its handler goes on until the route's [timeout](middleware.md#timeouts), 30 seconds by default. Give slow routes a timeout below the proxy's, or raise the proxy's.

<a name="logs"></a>
### Logs

Cloud collects what the application writes to standard output and standard error. Laravel Omega logs to standard error by default; see [Logging](logging.md) to choose channels and formats.
